// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a cluster already has of what models run on: its cert-manager, its
//! KServe, the kinds of a model's router, a default StorageClass, and Argo
//! CD's application for the models. Tenir uses what is there and never
//! installs over it, so this is read before anything is planned for a model.
//!
//! A cert-manager and a KServe are cluster-wide, so a cluster has one of
//! each at most, wherever its pods run. The kinds alone do not say that one
//! is there: Argo CD deletes no kind, so one that was removed leaves them.
//! What runs it does: its webhook's configuration, or a Deployment of it.

use std::collections::{BTreeMap, BTreeSet};

use k8s_openapi::api::admissionregistration::v1::{
    MutatingWebhookConfiguration, ValidatingWebhookConfiguration, WebhookClientConfig,
};
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::core::v1::ConfigMap;
use k8s_openapi::api::storage::v1::StorageClass;
use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kube::api::{ApiResource, GroupVersionKind, ListParams};
use serde::{Deserialize, Serialize};

use crate::client::{Error, Reader};
use crate::collect::image;
use crate::gitops::AppRef;

/// What the reading asks beyond what is always the same.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asked {
    /// The version of KServe that this release of Tenir works with.
    pub kserve: String,
    /// Argo CD's application for the models.
    pub application: AppRef,
}

/// What the cluster has of what models run on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Seen {
    pub cert_manager: There,
    pub kserve: There,
    /// The kinds of a model's router that the cluster has from someone else,
    /// by name and in order. A KServe that is there brought its own.
    pub router_kinds: Vec<String>,
    /// The cluster's default StorageClass.
    pub default_storage_class: Option<String>,
    /// Whether Argo CD has the models' application.
    pub application: bool,
    pub served: Served,
}

/// Whether the cluster has a cert-manager, or a KServe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum There {
    /// None, or only the kinds that a removed one left.
    Nothing,
    /// Tenir's own: Argo CD applied it from the record.
    Tenirs,
    /// Someone else's, which Tenir uses.
    Usable { version: String, namespace: String },
    /// Someone else's, which models cannot run on as it is, with why and what
    /// to do.
    Unusable(String),
}

/// The language models that KServe serves on the cluster, whoever made them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Served {
    /// Each as `<namespace>/<name>`, in order.
    Read(Vec<String>),
    /// Why they could not be read.
    Unread(String),
}

const CERT_MANAGER_KINDS: [&str; 6] = [
    "certificaterequests.cert-manager.io",
    "certificates.cert-manager.io",
    "challenges.acme.cert-manager.io",
    "clusterissuers.cert-manager.io",
    "issuers.cert-manager.io",
    "orders.acme.cert-manager.io",
];
const KSERVE_KINDS: [&str; 4] = [
    "clusterstoragecontainers.serving.kserve.io",
    "inferenceservices.serving.kserve.io",
    "llminferenceserviceconfigs.serving.kserve.io",
    "llminferenceservices.serving.kserve.io",
];
const MODELS_KIND: &str = "llminferenceservices.serving.kserve.io";
const PRESETS_KIND: &str = "llminferenceserviceconfigs.serving.kserve.io";
/// The kinds of a model's router, which a cluster may bring without KServe,
/// as GKE does, each with the version that Tenir writes.
const ROUTER_KINDS: [(&str, &str, &str); 2] = [
    ("inferenceobjectives.llm-d.ai", "llm-d.ai", "v1alpha2"),
    (
        "inferencepools.inference.networking.k8s.io",
        "inference.networking.k8s.io",
        "v1",
    ),
];
/// The preset that a model without a router of KServe's starts from.
const PRESET: &str = "kserve-config-llm-template";
/// Tenir's application in Argo CD, which applies the platform's own objects.
const TENIR_SYSTEM: &str = "tenir-system";

/// An object's name, and what says who applied it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Named {
    name: String,
    tenirs: bool,
}

/// Whether Argo CD applied the object for Tenir's platform. It marks what
/// it applies with an annotation, or with a label where it is set up so.
fn tenirs(meta: &ObjectMeta) -> bool {
    let tracked = meta
        .annotations
        .as_ref()
        .and_then(|a| a.get("argocd.argoproj.io/tracking-id"))
        .is_some_and(|id| id.split(':').next() == Some(TENIR_SYSTEM));
    let labelled = meta
        .labels
        .as_ref()
        .and_then(|l| l.get("app.kubernetes.io/instance"))
        .is_some_and(|name| name == TENIR_SYSTEM);
    tracked || labelled
}

fn named(meta: &ObjectMeta) -> Named {
    Named {
        name: meta.name.clone().unwrap_or_default(),
        tenirs: tenirs(meta),
    }
}

/// A webhook configuration: the names of its webhooks and the namespaces of
/// the services they call.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Webhooks {
    object: Named,
    webhooks: Vec<String>,
    namespaces: BTreeSet<String>,
}

fn webhooks<'a>(
    meta: &ObjectMeta,
    each: impl Iterator<Item = (&'a String, &'a WebhookClientConfig)>,
) -> Webhooks {
    let mut found = Webhooks {
        object: named(meta),
        ..Webhooks::default()
    };
    for (name, config) in each {
        found.webhooks.push(name.clone());
        found
            .namespaces
            .extend(config.service.as_ref().map(|s| s.namespace.clone()));
    }
    found
}

/// A Deployment, as far as it says what it runs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Runs {
    object: Named,
    namespace: String,
    images: Vec<String>,
    /// What its label says of the version.
    version: Option<String>,
    ready: i32,
    wanted: i32,
}

fn runs(deployment: &Deployment) -> Runs {
    let spec = deployment.spec.as_ref();
    Runs {
        object: named(&deployment.metadata),
        namespace: deployment.metadata.namespace.clone().unwrap_or_default(),
        images: spec
            .and_then(|s| s.template.spec.as_ref())
            .map(|pod| {
                pod.containers
                    .iter()
                    .filter_map(|c| c.image.clone())
                    .collect()
            })
            .unwrap_or_default(),
        version: deployment
            .metadata
            .labels
            .as_ref()
            .and_then(|l| l.get("app.kubernetes.io/version"))
            .cloned(),
        ready: deployment
            .status
            .as_ref()
            .and_then(|s| s.ready_replicas)
            .unwrap_or_default(),
        wanted: spec.and_then(|s| s.replicas).unwrap_or(1),
    }
}

impl Runs {
    /// Whether one of its images has one of these names, whatever the
    /// registry, or it has one of these names itself.
    fn is(&self, images: &[&str], names: &[&str]) -> bool {
        names.contains(&self.object.name.as_str())
            || self.images.iter().any(|i| images.contains(&base(i)))
    }

    /// The version: its image's tag, or else what its label says.
    fn version(&self, images: &[&str]) -> Option<String> {
        self.images
            .iter()
            .filter(|i| images.is_empty() || images.contains(&base(i)))
            .find_map(|i| image::version(i).filter(|v| !v.starts_with("sha256:")))
            .or_else(|| self.version.clone())
    }

    fn at(&self) -> String {
        format!("{}/{}", self.namespace, self.object.name)
    }
}

/// An image's last name, without its registry, tag and digest.
fn base(image: &str) -> &str {
    let name = image.split('@').next().unwrap_or(image);
    let last = name.rsplit('/').next().unwrap_or(name);
    last.split(':').next().unwrap_or(last)
}

const CERT_MANAGER_IMAGES: [&str; 3] = [
    "cert-manager-cainjector",
    "cert-manager-controller",
    "cert-manager-webhook",
];
const CERT_MANAGER_NAMES: [&str; 3] = [
    "cert-manager",
    "cert-manager-cainjector",
    "cert-manager-webhook",
];
/// KServe's controller for language models, and the one for its other kinds.
const LANGUAGE_IMAGE: &str = "llmisvc-controller";
const LANGUAGE_NAME: &str = "llmisvc-controller-manager";
const KSERVE_IMAGE: &str = "kserve-controller";
const KSERVE_NAME: &str = "kserve-controller-manager";

/// Everything read, before it is judged.
#[derive(Debug, Clone, Default)]
struct Read {
    kinds: Vec<Named>,
    /// The versions that each API group serves.
    groups: BTreeMap<String, Vec<String>>,
    webhooks: Vec<Webhooks>,
    deployments: Vec<Runs>,
    /// Whether KServe's preset is there, by namespace, where it could be
    /// read.
    preset: BTreeMap<String, bool>,
    /// Whether KServe is set to have its models serve TLS, by namespace.
    tls: BTreeSet<String>,
}

impl Read {
    fn there(&self, names: &[&str]) -> Vec<&Named> {
        self.kinds
            .iter()
            .filter(|k| names.contains(&k.name.as_str()))
            .collect()
    }

    fn serves(&self, group: &str, version: &str) -> bool {
        self.groups
            .get(group)
            .is_some_and(|versions| versions.iter().any(|v| v == version))
    }

    /// The webhook configurations with a webhook whose name holds `part`.
    fn configured(&self, part: &str) -> Vec<&Webhooks> {
        self.webhooks
            .iter()
            .filter(|w| w.webhooks.iter().any(|name| name.contains(part)))
            .collect()
    }

    fn running(&self, images: &[&str], names: &[&str]) -> Vec<&Runs> {
        self.deployments
            .iter()
            .filter(|d| d.is(images, names))
            .collect()
    }

    fn cert_manager(&self) -> There {
        let kinds = self.there(&CERT_MANAGER_KINDS);
        let configured = self.configured(CERT_MANAGER_WEBHOOK);
        let running = self.running(&CERT_MANAGER_IMAGES, &CERT_MANAGER_NAMES);
        if configured.is_empty() && running.is_empty() {
            return There::Nothing;
        }
        if any_tenirs(&configured, &running) {
            return There::Tenirs;
        }
        let Some(first) = running
            .iter()
            .find(|d| d.is(&CERT_MANAGER_IMAGES[1..2], &CERT_MANAGER_NAMES[..1]))
            .or(running.first())
        else {
            return left(&configured, "cert-manager");
        };
        let version = first.version(&[]).unwrap_or_else(|| "?".to_owned());
        let which = format!("cert-manager {version}, in namespace {}", first.namespace);
        let whole = ["certificates.cert-manager.io", "issuers.cert-manager.io"]
            .iter()
            .all(|kind| kinds.iter().any(|k| k.name == *kind));
        if !whole || !self.serves("cert-manager.io", "v1") {
            return There::Unusable(format!(
                "the cluster has {which}, and it does not serve Certificate and Issuer in cert-manager.io/v1, which models need. Upgrade it to a release that does, v1.0 or later. Tenir then uses it"
            ));
        }
        if let Some(why) = down(&running) {
            return There::Unusable(format!(
                "the cluster has {which}, which Tenir would use, and {why}. Repair it: Tenir goes on once it runs"
            ));
        }
        There::Usable {
            version,
            namespace: first.namespace.clone(),
        }
    }

    fn kserve(&self, wanted: &str) -> There {
        let configured = self.configured(KSERVE_WEBHOOK);
        let running = self.running(
            &[LANGUAGE_IMAGE, KSERVE_IMAGE],
            &[LANGUAGE_NAME, KSERVE_NAME],
        );
        if configured.is_empty() && running.is_empty() {
            return There::Nothing;
        }
        if any_tenirs(&configured, &running) {
            return There::Tenirs;
        }
        let Some(first) = running.first() else {
            return left(&configured, "KServe");
        };
        let ways = format!(
            "Tenir never changes a KServe that is not its own. Bring it to {wanted} with its controller for language models, and Tenir uses it. Or remove it, and Tenir installs its own"
        );
        let Some(language) = running
            .iter()
            .find(|d| d.is(&[LANGUAGE_IMAGE], &[LANGUAGE_NAME]))
        else {
            return There::Unusable(format!(
                "the cluster has KServe {}, in namespace {}, without its controller for language models, and Tenir needs KServe {wanted} with it. {ways}",
                first.version(&[KSERVE_IMAGE]).as_deref().unwrap_or("?"),
                first.namespace
            ));
        };
        let namespace = &language.namespace;
        let version = language.version(&[LANGUAGE_IMAGE]);
        if version.as_deref() != Some(wanted) {
            return There::Unusable(match version {
                Some(version) => format!(
                    "the cluster has KServe {version}, in namespace {namespace}, and Tenir needs KServe {wanted}. {ways}"
                ),
                None => format!(
                    "the cluster has a KServe in namespace {namespace} whose image does not say its version, {}, and Tenir needs KServe {wanted}. {ways}",
                    language.images.join(", ")
                ),
            });
        }
        let which = format!("the cluster has KServe {wanted}, in namespace {namespace}");
        let mut lacks: Vec<String> = [MODELS_KIND, PRESETS_KIND]
            .iter()
            .filter(|kind| self.there(&[**kind]).is_empty())
            .map(ToString::to_string)
            .collect();
        for (kind, group, version) in ROUTER_KINDS {
            if self.there(&[kind]).is_empty() || !self.serves(group, version) {
                lacks.push(format!("{kind} in {version}"));
            }
        }
        if !lacks.is_empty() {
            return There::Unusable(format!(
                "{which}, and it lacks the kinds {}, which models need. Apply them from KServe's charts for {wanted}. Tenir then uses it",
                lacks.join(", ")
            ));
        }
        if self.preset.get(namespace) == Some(&false) {
            return There::Unusable(format!(
                "{which}, and it lacks the preset {PRESET}, from which a model's server starts. Apply it from KServe's charts for {wanted}. Tenir then uses it"
            ));
        }
        if self.tls.contains(namespace) {
            return There::Unusable(format!(
                "{which}, and its settings have models serve TLS (enableLLMInferenceServiceTLS in the ConfigMap {namespace}/{SETTINGS}), which Tenir's door in front of models does not speak to them. Turn it off, and Tenir uses it"
            ));
        }
        if let Some(why) = down(&[language]) {
            return There::Unusable(format!(
                "{which}, which Tenir would use, and {why}. Repair it: Tenir goes on once it runs"
            ));
        }
        There::Usable {
            version: wanted.to_owned(),
            namespace: namespace.clone(),
        }
    }

    /// The kinds of a model's router that are not Tenir's.
    fn router_kinds(&self) -> Vec<String> {
        ROUTER_KINDS
            .iter()
            .filter_map(|(kind, _, _)| self.kinds.iter().find(|k| k.name == *kind))
            .filter(|kind| !kind.tenirs)
            .map(|kind| kind.name.clone())
            .collect()
    }
}

/// How cert-manager and KServe name their webhooks, whatever the
/// configuration that holds one is called.
const CERT_MANAGER_WEBHOOK: &str = "webhook.cert-manager.io";
const KSERVE_WEBHOOK: &str = "kserve-webhook-server";
/// KServe's settings, in its namespace.
const SETTINGS: &str = "inferenceservice-config";

fn any_tenirs(configured: &[&Webhooks], running: &[&Runs]) -> bool {
    configured.iter().any(|w| w.object.tenirs) || running.iter().any(|d| d.object.tenirs)
}

/// A webhook's configuration without a Deployment: the API server calls a
/// webhook that nobody answers.
fn left(configured: &[&Webhooks], what: &str) -> There {
    let names: BTreeSet<&str> = configured.iter().map(|w| w.object.name.as_str()).collect();
    There::Unusable(format!(
        "the cluster has the webhook configuration {} of a {what}, and no Deployment that runs one. If a removed {what} left it, delete it, and Tenir installs its own. Else repair that {what}, and Tenir uses it",
        names.into_iter().collect::<Vec<_>>().join(", ")
    ))
}

/// Which of these Deployments does not run.
fn down(running: &[&Runs]) -> Option<String> {
    let short: Vec<String> = running
        .iter()
        .filter(|d| d.ready < 1)
        .map(|d| {
            format!(
                "Deployment {} has {} of {} pods ready",
                d.at(),
                d.ready,
                d.wanted
            )
        })
        .collect();
    (!short.is_empty()).then(|| short.join(", and "))
}

/// Reads what the cluster has of what models run on, or says what could not
/// be read.
pub async fn read(reader: &Reader, asked: &Asked) -> Result<Seen, String> {
    let all = ListParams::default();
    let failed = |what: &str| {
        let what = what.to_owned();
        move |e: Error| format!("{what}: {}", crate::collect::unread(&e))
    };
    let kinds = reader
        .list_metadata::<CustomResourceDefinition>(&all)
        .await
        .map_err(failed("its kinds"))?
        .items
        .iter()
        .map(|crd| named(&crd.metadata))
        .collect();
    let groups: BTreeMap<String, Vec<String>> = reader
        .api_groups()
        .await
        .map_err(failed("its API groups"))?
        .groups
        .into_iter()
        .map(|g| (g.name, g.versions.into_iter().map(|v| v.version).collect()))
        .collect();
    let mut found = Read {
        kinds,
        groups,
        ..Read::default()
    };
    let validating = reader
        .list::<ValidatingWebhookConfiguration>(&all)
        .await
        .map_err(failed("its webhook configurations"))?;
    for item in &validating.items {
        let each = item.webhooks.iter().flatten();
        found.webhooks.push(webhooks(
            &item.metadata,
            each.map(|w| (&w.name, &w.client_config)),
        ));
    }
    let mutating = reader
        .list::<MutatingWebhookConfiguration>(&all)
        .await
        .map_err(failed("its webhook configurations"))?;
    for item in &mutating.items {
        let each = item.webhooks.iter().flatten();
        found.webhooks.push(webhooks(
            &item.metadata,
            each.map(|w| (&w.name, &w.client_config)),
        ));
    }
    found.deployments = deployments(reader, &found)
        .await
        .map_err(failed("its Deployments"))?;
    of_kserve(reader, &mut found).await;
    let default_storage_class = reader
        .list::<StorageClass>(&all)
        .await
        .map_err(failed("its storage classes"))?
        .items
        .into_iter()
        .find(|class| {
            class
                .metadata
                .annotations
                .as_ref()
                .and_then(|a| a.get(crate::collect::DEFAULT_CLASS))
                .is_some_and(|v| v == "true")
        })
        .and_then(|class| class.metadata.name);
    let application = ApiResource::from_gvk(&GroupVersionKind::gvk(
        "argoproj.io",
        "v1alpha1",
        "Application",
    ));
    let application = reader
        .get_dynamic(
            &application,
            Some(&asked.application.namespace),
            &asked.application.name,
        )
        .await
        .map_err(failed("Argo CD's applications"))?
        .is_some();
    let served = if found.there(&[MODELS_KIND]).is_empty() {
        Served::Read(Vec::new())
    } else {
        served(reader, &found).await
    };
    Ok(Seen {
        cert_manager: found.cert_manager(),
        kserve: found.kserve(&asked.kserve),
        router_kinds: found.router_kinds(),
        default_storage_class,
        application,
        served,
    })
}

/// The Deployments to look for a cert-manager and a KServe among: those of
/// the namespaces their webhooks call, and every one where the kinds of
/// either are there and no webhook says where it runs.
async fn deployments(reader: &Reader, found: &Read) -> Result<Vec<Runs>, Error> {
    let all = ListParams::default();
    let mut namespaces = BTreeSet::new();
    let mut everywhere = false;
    for (webhook, kinds) in [
        (CERT_MANAGER_WEBHOOK, &CERT_MANAGER_KINDS[..]),
        (KSERVE_WEBHOOK, &KSERVE_KINDS[..]),
    ] {
        let at: BTreeSet<String> = found
            .configured(webhook)
            .iter()
            .flat_map(|w| w.namespaces.iter().cloned())
            .collect();
        everywhere |= at.is_empty() && !found.there(kinds).is_empty();
        namespaces.extend(at);
    }
    let mut listed = Vec::new();
    if everywhere {
        listed.extend(reader.list::<Deployment>(&all).await?.items);
    } else {
        for namespace in &namespaces {
            listed.extend(reader.list_in::<Deployment>(namespace, &all).await?.items);
        }
    }
    Ok(listed.iter().map(runs).collect())
}

/// What a KServe is set to. The keeper may read the preset only once the
/// platform serves models, so what cannot be read here is left out.
async fn of_kserve(reader: &Reader, found: &mut Read) {
    let namespaces: BTreeSet<String> = found
        .running(&[LANGUAGE_IMAGE], &[LANGUAGE_NAME])
        .iter()
        .map(|d| d.namespace.clone())
        .collect();
    let version = kserve_version(found);
    let presets = ApiResource::from_gvk(&GroupVersionKind::gvk(
        "serving.kserve.io",
        &version,
        "LLMInferenceServiceConfig",
    ));
    for namespace in namespaces {
        if let Ok(preset) = reader.get_dynamic(&presets, Some(&namespace), PRESET).await {
            found.preset.insert(namespace.clone(), preset.is_some());
        }
        if let Ok(Some(settings)) = reader.get_in::<ConfigMap>(&namespace, SETTINGS).await
            && serves_tls(&settings)
        {
            found.tls.insert(namespace);
        }
    }
}

fn serves_tls(settings: &ConfigMap) -> bool {
    settings
        .data
        .as_ref()
        .and_then(|data| data.get("ingress"))
        .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
        .is_some_and(|ingress| ingress["enableLLMInferenceServiceTLS"] == true)
}

/// The version of KServe's kinds for language models to read them in.
fn kserve_version(found: &Read) -> String {
    let served = found.groups.get("serving.kserve.io");
    ["v1alpha2", "v1alpha1"]
        .into_iter()
        .find(|v| served.is_some_and(|all| all.iter().any(|a| a == v)))
        .unwrap_or("v1alpha2")
        .to_owned()
}

async fn served(reader: &Reader, found: &Read) -> Served {
    let models = ApiResource::from_gvk(&GroupVersionKind::gvk(
        "serving.kserve.io",
        &kserve_version(found),
        "LLMInferenceService",
    ));
    match reader
        .list_dynamic(&models, None, &ListParams::default())
        .await
    {
        Ok(list) => {
            let mut names: Vec<String> = list
                .items
                .iter()
                .map(|m| {
                    format!(
                        "{}/{}",
                        m.metadata.namespace.as_deref().unwrap_or_default(),
                        m.metadata.name.as_deref().unwrap_or_default()
                    )
                })
                .collect();
            names.sort();
            Served::Read(names)
        }
        Err(e) => Served::Unread(crate::collect::unread(&e)),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const KSERVE: &str = "v0.21.0";

    fn kind(name: &str) -> Named {
        Named {
            name: name.to_owned(),
            tenirs: false,
        }
    }

    fn deployment(namespace: &str, name: &str, image: &str, ready: i32) -> Runs {
        runs(
            &serde_json::from_value(json!({
                "metadata": { "namespace": namespace, "name": name },
                "spec": {
                    "replicas": 1,
                    "selector": {},
                    "template": { "spec": { "containers": [{ "name": "main", "image": image }] } },
                },
                "status": { "readyReplicas": ready },
            }))
            .unwrap(),
        )
    }

    fn webhook(name: &str, webhook: &str, namespace: &str) -> Webhooks {
        Webhooks {
            object: kind(name),
            webhooks: vec![webhook.to_owned()],
            namespaces: BTreeSet::from([namespace.to_owned()]),
        }
    }

    /// cert-manager at `version` in `certs`, with its kinds.
    fn cert_manager(version: &str) -> Read {
        Read {
            kinds: CERT_MANAGER_KINDS.map(kind).to_vec(),
            groups: BTreeMap::from([("cert-manager.io".to_owned(), vec!["v1".to_owned()])]),
            webhooks: vec![webhook("acme-webhook", "webhook.cert-manager.io", "certs")],
            deployments: ["controller", "webhook", "cainjector"]
                .iter()
                .map(|part| {
                    let image =
                        format!("registry.acme.example:5000/certs/cert-manager-{part}:{version}");
                    deployment("certs", &format!("acme-{part}"), &image, 1)
                })
                .collect(),
            ..Read::default()
        }
    }

    /// A whole KServe at `version` in `kserve`, with the router's kinds.
    fn kserve(version: &str) -> Read {
        Read {
            kinds: KSERVE_KINDS
                .iter()
                .copied()
                .chain(ROUTER_KINDS.iter().map(|(name, _, _)| *name))
                .map(kind)
                .collect(),
            groups: ROUTER_KINDS
                .iter()
                .map(|(_, group, version)| (group.to_string(), vec![version.to_string()]))
                .collect(),
            webhooks: vec![webhook(
                "llminferenceservice.serving.kserve.io",
                "llminferenceservice.kserve-webhook-server.v1alpha2.validator",
                "kserve",
            )],
            deployments: vec![deployment(
                "kserve",
                "llmisvc-controller-manager",
                &format!("docker.io/kserve/llmisvc-controller:{version}@sha256:00"),
                1,
            )],
            preset: BTreeMap::from([("kserve".to_owned(), true)]),
            ..Read::default()
        }
    }

    fn unusable(there: There) -> String {
        match there {
            There::Unusable(why) => why,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn kinds_that_nothing_runs_are_what_a_removed_one_left() {
        assert_eq!(Read::default().cert_manager(), There::Nothing);
        assert_eq!(Read::default().kserve(KSERVE), There::Nothing);
        let left = |mut read: Read| {
            read.webhooks.clear();
            read.deployments.clear();
            read
        };
        assert_eq!(left(cert_manager("v1.21.4")).cert_manager(), There::Nothing);
        assert_eq!(left(kserve(KSERVE)).kserve(KSERVE), There::Nothing);
        // A Deployment of something else is none of them.
        let mut other = left(cert_manager("v1.21.4"));
        other.deployments = vec![deployment(
            "certs",
            "approver",
            "quay.io/jetstack/cert-manager-approver-policy:v0.1.0",
            1,
        )];
        assert_eq!(other.cert_manager(), There::Nothing);
    }

    #[test]
    fn a_cert_manager_of_any_version_is_used_while_it_serves_v1_and_runs() {
        assert_eq!(
            cert_manager("v1.12.0").cert_manager(),
            There::Usable {
                version: "v1.12.0".into(),
                namespace: "certs".into()
            }
        );
        let mut old = cert_manager("v0.16.1");
        old.groups
            .insert("cert-manager.io".into(), vec!["v1alpha2".into()]);
        let why = unusable(old.cert_manager());
        assert!(
            why.contains("cert-manager v0.16.1, in namespace certs") && why.contains("Upgrade it"),
            "{why}"
        );
        let mut down = cert_manager("v1.12.0");
        down.deployments[1].ready = 0;
        let why = unusable(down.cert_manager());
        assert!(
            why.contains("Deployment certs/acme-webhook has 0 of 1 pods ready"),
            "{why}"
        );
        let mut gone = cert_manager("v1.12.0");
        gone.deployments.clear();
        let why = unusable(gone.cert_manager());
        assert!(
            why.contains("the webhook configuration acme-webhook"),
            "{why}"
        );
    }

    #[test]
    fn a_kserve_is_used_only_at_the_version_tenir_works_with() {
        assert_eq!(
            kserve(KSERVE).kserve(KSERVE),
            There::Usable {
                version: KSERVE.into(),
                namespace: "kserve".into()
            }
        );
        for (read, says) in [
            (kserve("v0.20.0"), "has KServe v0.20.0, in namespace kserve"),
            (kserve("v0.22.0"), "has KServe v0.22.0, in namespace kserve"),
            (
                {
                    let mut read = kserve(KSERVE);
                    read.deployments[0].images = vec!["acme/llmisvc-controller@sha256:00".into()];
                    read
                },
                "does not say its version",
            ),
            (
                {
                    let mut read = kserve(KSERVE);
                    read.deployments = vec![deployment(
                        "kserve",
                        "kserve-controller-manager",
                        "docker.io/kserve/kserve-controller:v0.21.0",
                        1,
                    )];
                    read
                },
                "without its controller for language models",
            ),
        ] {
            let why = unusable(read.kserve(KSERVE));
            assert!(why.contains(says), "{why}");
            assert!(why.contains("Tenir needs KServe v0.21.0"), "{why}");
            assert!(
                why.contains("Tenir never changes a KServe that is not its own"),
                "{why}"
            );
        }
    }

    #[test]
    fn a_kserve_that_cannot_serve_tenir_s_models_says_what_it_lacks() {
        let with = |change: fn(&mut Read)| {
            let mut read = kserve(KSERVE);
            change(&mut read);
            unusable(read.kserve(KSERVE))
        };
        let why = with(|r| {
            r.kinds.retain(|k| k.name != "inferenceobjectives.llm-d.ai");
        });
        assert!(
            why.contains("lacks the kinds inferenceobjectives.llm-d.ai in v1alpha2"),
            "{why}"
        );
        let why = with(|r| {
            r.preset.insert("kserve".into(), false);
        });
        assert!(
            why.contains("lacks the preset kserve-config-llm-template"),
            "{why}"
        );
        let why = with(|r| {
            r.tls.insert("kserve".into());
        });
        assert!(why.contains("enableLLMInferenceServiceTLS"), "{why}");
        let why = with(|r| r.deployments[0].ready = 0);
        assert!(why.contains("has 0 of 1 pods ready"), "{why}");
        // What the keeper may not read yet is no fault of the KServe.
        let mut unread = kserve(KSERVE);
        unread.preset.clear();
        assert!(matches!(unread.kserve(KSERVE), There::Usable { .. }));
    }

    #[test]
    fn what_argo_cd_applied_for_tenir_is_tenir_s_own() {
        let mut read = cert_manager("v1.21.4");
        read.deployments[0].object.tenirs = true;
        assert_eq!(read.cert_manager(), There::Tenirs);
        let mut read = kserve(KSERVE);
        read.webhooks[0].object.tenirs = true;
        assert_eq!(read.kserve(KSERVE), There::Tenirs);
        let meta = |key: &str, field: &str, value: &str| -> ObjectMeta {
            serde_json::from_value(json!({ field: { key: value } })).unwrap()
        };
        let id = "argocd.argoproj.io/tracking-id";
        for (meta, own) in [
            (
                meta(id, "annotations", "tenir-system:apps/Deployment:kserve/x"),
                true,
            ),
            (
                meta(id, "annotations", "tenir-system-b:apps/Deployment:a/x"),
                false,
            ),
            (
                meta("app.kubernetes.io/instance", "labels", "tenir-system"),
                true,
            ),
            (
                meta("app.kubernetes.io/instance", "labels", "cert-manager"),
                false,
            ),
            (ObjectMeta::default(), false),
        ] {
            assert_eq!(tenirs(&meta), own, "{meta:?}");
        }
    }

    #[test]
    fn the_router_s_kinds_are_named_unless_tenir_applied_them() {
        let mut read = Read {
            kinds: ROUTER_KINDS.iter().map(|(name, _, _)| kind(name)).collect(),
            ..Read::default()
        };
        assert_eq!(
            read.router_kinds(),
            [
                "inferenceobjectives.llm-d.ai",
                "inferencepools.inference.networking.k8s.io"
            ]
        );
        read.kinds[0].tenirs = true;
        assert_eq!(
            read.router_kinds(),
            ["inferencepools.inference.networking.k8s.io"]
        );
    }

    #[test]
    fn a_kserve_says_in_its_settings_whether_its_models_serve_tls() {
        let settings = |ingress: &str| -> ConfigMap {
            serde_json::from_value(json!({ "data": { "ingress": ingress } })).unwrap()
        };
        assert!(serves_tls(&settings(
            r#"{ "enableLLMInferenceServiceTLS": true }"#
        )));
        assert!(!serves_tls(&settings(r#"{ "ingressClassName": "istio" }"#)));
        assert!(!serves_tls(&ConfigMap::default()));
    }
}
