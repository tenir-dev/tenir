// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a cluster already has of what models run on: its cert-manager, its
//! KServe, its KEDA, the kinds of a model's router, a default StorageClass, the
//! namespaces that Tenir's packs bring, and Argo CD's applications. Tenir uses what is there and never
//! installs over it, so this is read before anything is planned for a model.
//!
//! A cert-manager, a KServe and a KEDA are cluster-wide, so a cluster has one of
//! each at most, wherever its pods run. The kinds alone do not say that one
//! is there: Argo CD deletes no kind, so one that was removed leaves them.
//! What runs it does: its webhook's configuration, or a Deployment of it.

use std::collections::{BTreeMap, BTreeSet};

use k8s_openapi::api::admissionregistration::v1::{
    MutatingWebhookConfiguration, ValidatingWebhookConfiguration, WebhookClientConfig,
};
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::core::v1::{ConfigMap, Namespace, Service};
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
    /// Argo CD's applications for what models run on and for the models.
    pub applications: Vec<AppRef>,
}

/// What the cluster has of what models run on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Seen {
    pub cert_manager: There,
    pub kserve: There,
    /// Its KEDA, which only a model that may have more than one copy needs.
    /// Another holder of the API that KEDA answers is one that cannot be used.
    #[serde(default)]
    pub keda: There,
    /// The kinds of a model's router that the cluster has from someone else,
    /// by name and in order. A KServe that is there brought its own.
    pub router_kinds: Vec<String>,
    /// The cluster's default StorageClass.
    pub default_storage_class: Option<String>,
    /// The applications that were asked for and that Argo CD lacks, by name.
    pub no_application: Vec<String>,
    /// The applications that Argo CD has and that the keeper may not pin, by
    /// name. The keeper says so once it has tried: no read of the cluster
    /// does.
    pub unpinned: Vec<String>,
    /// The namespaces that Tenir's own packs for models take, of those that
    /// the cluster has and Tenir did not bring.
    pub namespaces: Vec<String>,
    pub served: Served,
    /// KEDA's ScaledObjects on the cluster, whoever made them.
    #[serde(default)]
    pub scaled: Served,
}

/// Whether the cluster has a cert-manager, a KServe, or a KEDA.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum There {
    /// None, or only the kinds that a removed one left.
    #[default]
    Nothing,
    /// Tenir's own: Argo CD applied it from the record.
    Tenirs,
    /// Someone else's, which Tenir uses.
    Usable { version: String, namespace: String },
    /// Someone else's, which models cannot run on as it is, with why and what
    /// to do.
    Unusable(String),
}

/// The objects of one kind on the cluster, whoever made them: the language
/// models that KServe serves, or what KEDA scales.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Served {
    /// Each as `<namespace>/<name>`, in order.
    Read(Vec<String>),
    /// Why they could not be read.
    Unread(String),
}

impl Default for Served {
    fn default() -> Self {
        Self::Read(Vec::new())
    }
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
const KEDA_KINDS: [&str; 2] = ["scaledjobs.keda.sh", SCALED_KIND];
const SCALED_KIND: &str = "scaledobjects.keda.sh";
/// The oldest KEDA whose Prometheus trigger has `ignoreNullValues`: set to
/// `false`, it makes a number that is missing an error and not a zero.
const OLDEST_KEDA: &str = "2.8.0";
/// What answers for the cluster's external metrics. One Service alone can.
const EXTERNAL_METRICS: &str = "v1beta1.external.metrics.k8s.io";
const KSERVE_GROUP: &str = "serving.kserve.io";
const MODELS_KIND: &str = "llminferenceservices.serving.kserve.io";
const SERVICES_KIND: &str = "inferenceservices.serving.kserve.io";
const PRESETS_KIND: &str = "llminferenceserviceconfigs.serving.kserve.io";
/// The kinds of a model's router, which a cluster may bring without KServe,
/// as GKE does, each with the version that Tenir writes.
const ROUTER_KINDS: [(&str, &str); 2] = [
    ("inferenceobjectives.llm-d.ai", "v1alpha2"),
    ("inferencepools.inference.networking.k8s.io", "v1"),
];
/// What says on the kinds of a router that Tenir's own KServe pack brought
/// them. Argo CD marks no custom resource definition as one it applied, so
/// the pack writes a label of Tenir's own.
const OWN_KIND: (&str, &str) = ("app.kubernetes.io/managed-by", "tenir");
/// The preset that a model without a router of KServe's starts from.
const PRESET: &str = "kserve-config-llm-template";
/// Tenir's application in Argo CD that applies what models run on.
const TENIR_SERVING: &str = "tenir-serving";
/// How the namespaces that hold models begin.
const MODELS_NAMESPACES: &str = "tenir-models-";
/// The namespaces that KServe, the door in front of models, Tenir's
/// Prometheus and KEDA are in, and that go with everything in them when Tenir removes
/// these. cert-manager's stays, whoever made it.
const OWN_NAMESPACES: [&str; 4] = ["keda", "kserve", "tenir-models", "tenir-prometheus"];

/// An object's name, and whether Argo CD applied it for Tenir.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Named {
    name: String,
    tenirs: bool,
}

/// A kind of a model's router.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct RouterKind {
    name: String,
    /// Whether Tenir's KServe pack brought it ([`OWN_KIND`]).
    tenirs: bool,
    /// The versions it is served in.
    serves: Vec<String>,
}

fn router_kind(crd: &CustomResourceDefinition) -> RouterKind {
    let (key, value) = OWN_KIND;
    RouterKind {
        name: crd.metadata.name.clone().unwrap_or_default(),
        tenirs: crd
            .metadata
            .labels
            .as_ref()
            .and_then(|l| l.get(key))
            .is_some_and(|v| v == value),
        serves: crd
            .spec
            .versions
            .iter()
            .filter(|v| v.served)
            .map(|v| v.name.clone())
            .collect(),
    }
}

/// Whether Argo CD applied the object from Tenir's record. It marks what
/// it applies with an annotation, or with a label where it is set up so.
pub fn tenirs(meta: &ObjectMeta) -> bool {
    let tracked = meta
        .annotations
        .as_ref()
        .and_then(|a| a.get("argocd.argoproj.io/tracking-id"))
        .is_some_and(|id| id.split(':').next() == Some(TENIR_SERVING));
    let labelled = meta
        .labels
        .as_ref()
        .and_then(|l| l.get("app.kubernetes.io/instance"))
        .is_some_and(|name| name == TENIR_SERVING);
    tracked || labelled
}

fn named(meta: &ObjectMeta) -> Named {
    Named {
        name: meta.name.clone().unwrap_or_default(),
        tenirs: tenirs(meta),
    }
}

/// A Service, by its namespace and its name.
type At = (String, String);

/// A webhook configuration: each webhook's name, and the Service it calls.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Webhooks {
    object: Named,
    webhooks: Vec<(String, Option<At>)>,
}

impl Webhooks {
    /// The Services that its webhooks whose name holds `part` call.
    fn calls(&self, part: &str) -> impl Iterator<Item = &At> {
        self.webhooks
            .iter()
            .filter(move |(name, _)| name.contains(part))
            .filter_map(|(_, service)| service.as_ref())
    }
}

fn webhooks<'a>(
    meta: &ObjectMeta,
    each: impl Iterator<Item = (&'a String, &'a WebhookClientConfig)>,
) -> Webhooks {
    Webhooks {
        object: named(meta),
        webhooks: each
            .map(|(name, config)| {
                let service = config.service.as_ref();
                (
                    name.clone(),
                    service.map(|s| (s.namespace.clone(), s.name.clone())),
                )
            })
            .collect(),
    }
}

/// A Deployment, as far as it says what it runs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Runs {
    object: Named,
    namespace: String,
    images: Vec<String>,
    labels: BTreeMap<String, String>,
    /// The labels of its pods, which a Service selects them by.
    pods: BTreeMap<String, String>,
    /// The namespaces it is set to watch, where it names some
    /// (`WATCH_NAMESPACE`).
    watches: Vec<String>,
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
        labels: deployment.metadata.labels.clone().unwrap_or_default(),
        pods: spec
            .and_then(|s| s.template.metadata.as_ref())
            .and_then(|m| m.labels.clone())
            .unwrap_or_default(),
        watches: spec
            .and_then(|s| s.template.spec.as_ref())
            .into_iter()
            .flat_map(|pod| &pod.containers)
            .flat_map(|c| c.env.iter().flatten())
            .filter(|env| env.name == "WATCH_NAMESPACE")
            .filter_map(|env| env.value.as_deref())
            .flat_map(|value| value.split(','))
            .map(|namespace| namespace.trim().to_owned())
            .filter(|namespace| !namespace.is_empty())
            .collect(),
        ready: deployment
            .status
            .as_ref()
            .and_then(|s| s.ready_replicas)
            .unwrap_or_default(),
        wanted: spec.and_then(|s| s.replicas).unwrap_or(1),
    }
}

/// A part of a cert-manager, a KServe or a KEDA, and what tells its Deployment: its
/// image, whatever the registry, its name, or the labels of its chart, which
/// stay where a chart renames it or takes a mirror's image.
struct Part {
    image: &'static str,
    name: &'static str,
    labels: &'static [(&'static str, &'static str)],
}

impl Runs {
    fn is(&self, part: &Part) -> bool {
        self.object.name == part.name
            || self.images.iter().any(|i| base(i) == part.image)
            || holds(&self.labels, part.labels.iter().copied())
    }

    /// The version: the tag of the part's image, or else what its label
    /// says, or else the tag of the only image it runs.
    fn version(&self, part: &Part) -> Option<String> {
        let tag = |image: &String| image::version(image).filter(|v| !v.starts_with("sha256:"));
        self.images
            .iter()
            .filter(|i| base(i) == part.image)
            .find_map(tag)
            .or_else(|| self.labels.get("app.kubernetes.io/version").cloned())
            .or_else(|| match self.images.as_slice() {
                [only] => tag(only),
                _ => None,
            })
    }

    fn at(&self) -> String {
        format!("{}/{}", self.namespace, self.object.name)
    }
}

/// Whether `labels` holds each of `wanted`, and `wanted` is not empty.
fn holds<'a>(
    labels: &BTreeMap<String, String>,
    wanted: impl Iterator<Item = (&'a str, &'a str)>,
) -> bool {
    let mut any = false;
    for (key, value) in wanted {
        any = true;
        if labels.get(key).map(String::as_str) != Some(value) {
            return false;
        }
    }
    any
}

/// An image's last name, without its registry, tag and digest.
fn base(image: &str) -> &str {
    let name = image.split('@').next().unwrap_or(image);
    let last = name.rsplit('/').next().unwrap_or(name);
    last.split(':').next().unwrap_or(last)
}

const CHART_NAME: &str = "app.kubernetes.io/name";
const CHART_COMPONENT: &str = "app.kubernetes.io/component";

const CERT_MANAGER_CONTROLLER: Part = Part {
    image: "cert-manager-controller",
    name: "cert-manager",
    labels: &[
        (CHART_NAME, "cert-manager"),
        (CHART_COMPONENT, "controller"),
    ],
};
const CERT_MANAGER_ANSWERS: Part = Part {
    image: "cert-manager-webhook",
    name: "cert-manager-webhook",
    labels: &[],
};
const CERT_MANAGER_INJECTOR: Part = Part {
    image: "cert-manager-cainjector",
    name: "cert-manager-cainjector",
    labels: &[(CHART_NAME, "cainjector"), (CHART_COMPONENT, "cainjector")],
};
/// KServe's controller for language models, and the one for its other kinds.
/// Each serves its own webhooks.
const LANGUAGE: Part = Part {
    image: "llmisvc-controller",
    name: "llmisvc-controller-manager",
    labels: &[("control-plane", "llmisvc-controller-manager")],
};
const SERVICES: Part = Part {
    image: "kserve-controller",
    name: "kserve-controller-manager",
    labels: &[("control-plane", "kserve-controller-manager")],
};
const SCALER: Part = Part {
    image: "keda",
    name: "keda-operator",
    labels: &[(CHART_NAME, "keda-operator")],
};
/// KEDA's metrics server, which answers for the cluster's external metrics.
const SCALER_ANSWERS: Part = Part {
    image: "keda-metrics-apiserver",
    name: "keda-metrics-apiserver",
    labels: &[(CHART_NAME, "keda-operator-metrics-apiserver")],
};

/// Who answers for the cluster's external metrics.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Answers {
    tenirs: bool,
    service: At,
}

/// Everything read, before it is judged.
#[derive(Debug, Clone, Default)]
struct Read {
    /// The names of the kinds that are there.
    kinds: BTreeSet<String>,
    /// Those of [`ROUTER_KINDS`] that are there.
    router: Vec<RouterKind>,
    /// The versions that each API group serves.
    groups: BTreeMap<String, Vec<String>>,
    webhooks: Vec<Webhooks>,
    /// What each Service that a webhook calls, or that answers for the external
    /// metrics, selects its pods by.
    services: BTreeMap<At, BTreeMap<String, String>>,
    deployments: Vec<Runs>,
    /// Whether KServe's preset is there, by namespace, where it could be
    /// read.
    preset: BTreeMap<String, bool>,
    /// Whether KServe is set to have its models serve TLS, by namespace.
    tls: BTreeSet<String>,
    /// The language models and the other services that KServe serves.
    models: Served,
    others: Served,
    /// The holder of [`EXTERNAL_METRICS`].
    external: Option<Answers>,
    /// KEDA's ScaledObjects.
    scaled: Served,
}

impl Read {
    fn there(&self, name: &str) -> bool {
        self.kinds.contains(name)
    }

    fn keda_kinds(&self) -> bool {
        KEDA_KINDS.iter().any(|kind| self.there(kind))
    }

    /// The Service that answers for the external metrics, where the cluster has
    /// KEDA's kinds, so that it may be a KEDA's.
    fn answers_for_keda(&self) -> impl Iterator<Item = &At> {
        self.external
            .iter()
            .map(|answers| &answers.service)
            .filter(|(namespace, name)| {
                self.keda_kinds() && !namespace.is_empty() && !name.is_empty()
            })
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
            .filter(|w| w.webhooks.iter().any(|(name, _)| name.contains(part)))
            .collect()
    }

    /// The Services that the webhooks whose name holds `part` call.
    fn called(&self, part: &str) -> BTreeSet<&At> {
        self.webhooks.iter().flat_map(|w| w.calls(part)).collect()
    }

    /// Whether `deployment` is behind one of `services`, whatever its name,
    /// its image and its labels.
    fn answers(&self, deployment: &Runs, services: &BTreeSet<&At>) -> bool {
        services.iter().any(|at| {
            at.0 == deployment.namespace
                && self.services.get(at).is_some_and(|selector| {
                    holds(
                        &deployment.pods,
                        selector.iter().map(|(k, v)| (k.as_str(), v.as_str())),
                    )
                })
        })
    }

    /// The Deployments that are `part`, or that answer the webhooks whose
    /// name holds `webhook`.
    fn running(&self, part: &Part, webhook: Option<&str>) -> Vec<&Runs> {
        let called = webhook.map(|w| self.called(w)).unwrap_or_default();
        self.deployments
            .iter()
            .filter(|d| d.is(part) || self.answers(d, &called))
            .collect()
    }

    fn manager(&self) -> There {
        let configured = self.configured(CERT_MANAGER_WEBHOOK);
        let controllers = self.running(&CERT_MANAGER_CONTROLLER, None);
        let answering = self.running(&CERT_MANAGER_ANSWERS, Some(CERT_MANAGER_WEBHOOK));
        let mut running = controllers.clone();
        running.extend(&answering);
        running.extend(self.running(&CERT_MANAGER_INJECTOR, None));
        let mut seen = BTreeSet::new();
        running.retain(|d| seen.insert(d.at()));
        if configured.is_empty() && running.is_empty() {
            return There::Nothing;
        }
        if any_tenirs(&configured, &running) {
            return There::Tenirs;
        }
        if !configured.is_empty() && answering.is_empty() {
            return self.cannot_tell(&configured, CERT_MANAGER_WEBHOOK, "cert-manager");
        }
        let Some(first) = controllers.first().or(running.first()) else {
            return There::Nothing;
        };
        let version = [&CERT_MANAGER_CONTROLLER, &CERT_MANAGER_ANSWERS]
            .into_iter()
            .chain([&CERT_MANAGER_INJECTOR])
            .find_map(|part| first.version(part))
            .unwrap_or_else(|| "of a version that its Deployment does not say".to_owned());
        let which = format!("cert-manager {version}, in namespace {}", first.namespace);
        let whole = self.there("certificates.cert-manager.io")
            && self.there("issuers.cert-manager.io")
            && self.serves("cert-manager.io", "v1");
        if !whole {
            return There::Unusable(format!(
                "the cluster has {which}, and it does not serve Certificate and Issuer in cert-manager.io/v1, which models need. Upgrade it to a release that does, v1.0 or later. Tenir then uses it"
            ));
        }
        if controllers.is_empty() {
            return There::Unusable(format!(
                "cert-manager {version} in namespace {} has no controller running, so it issues no certificate. Start it",
                first.namespace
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

    /// What says that a webhook of a `what` is there, and that Tenir does not
    /// see what answers it. The API server may still get its answers from
    /// there, so this never says to take anything away.
    fn cannot_tell(&self, configured: &[&Webhooks], part: &str, what: &str) -> There {
        let names: BTreeSet<&str> = configured.iter().map(|w| w.object.name.as_str()).collect();
        let called: Vec<String> = self
            .called(part)
            .into_iter()
            .map(|(namespace, name)| format!("{namespace}/{name}"))
            .collect();
        let behind = if called.is_empty() {
            "it calls no Service of the cluster".to_owned()
        } else {
            format!(
                "it calls the Service {}, and Tenir finds no Deployment behind that",
                called.join(", ")
            )
        };
        There::Unusable(format!(
            "the cluster has the webhook configuration {} of a {what}, and Tenir cannot tell what serves it: {behind}. Tenir installs no {what} beside one that may be there. It uses that {what} once its Deployment runs behind the Service",
            names.into_iter().collect::<Vec<_>>().join(", ")
        ))
    }

    fn kserve(&self, wanted: &str) -> There {
        let configured = self.configured(KSERVE_WEBHOOK);
        let languages = self.running(&LANGUAGE, Some(LANGUAGE_WEBHOOK));
        let mut running = languages.clone();
        running.extend(
            self.running(&SERVICES, Some(KSERVE_WEBHOOK))
                .into_iter()
                .filter(|d| !languages.contains(d)),
        );
        if configured.is_empty() && running.is_empty() {
            return self.kinds_in_the_way(wanted);
        }
        if any_tenirs(&configured, &running) {
            return There::Tenirs;
        }
        let Some(first) = running.first() else {
            return self.cannot_tell(&configured, KSERVE_WEBHOOK, "KServe");
        };
        let ways = |found: Option<&str>| match found {
            Some(found) if newer(found, wanted) => format!(
                "Tenir never changes a KServe that is not its own. Leave it at {found}: models start with a release of Tenir that works with it"
            ),
            _ => format!(
                "Upgrade it to {wanted} with its controller for language models, and Tenir uses it. Or remove it, and Tenir installs its own{}",
                self.taken_away()
            ),
        };
        let Some(language) = languages.first() else {
            if !self.configured(LANGUAGE_WEBHOOK).is_empty() {
                return self.cannot_tell(
                    &self.configured(LANGUAGE_WEBHOOK),
                    LANGUAGE_WEBHOOK,
                    "KServe",
                );
            }
            let version = first.version(&SERVICES);
            return There::Unusable(format!(
                "the cluster has KServe {}, in namespace {}, without its controller for language models, and Tenir needs KServe {wanted} with it. {}",
                version
                    .as_deref()
                    .unwrap_or("of a version that it does not say"),
                first.namespace,
                ways(version.as_deref())
            ));
        };
        let namespace = &language.namespace;
        let version = language.version(&LANGUAGE);
        if version.as_deref() != Some(wanted) {
            let ways = ways(version.as_deref());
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
            .filter(|kind| !self.there(kind))
            .map(ToString::to_string)
            .collect();
        for (kind, version) in ROUTER_KINDS {
            if !self
                .router
                .iter()
                .any(|k| k.name == kind && k.serves.iter().any(|v| v == version))
            {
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

    fn keda(&self) -> There {
        const ONE: &str = "One of a cluster alone can answer for its external metrics";
        let running = self.running(&SCALER, None);
        if any_tenirs(&[], &running) || self.external.as_ref().is_some_and(|e| e.tenirs) {
            return There::Tenirs;
        }
        let Some(first) = running.first() else {
            return match &self.external {
                None => self.keda_away(),
                Some(Answers { service, .. }) => There::Unusable(format!(
                    "the Service {}/{} answers for the cluster's external metrics (APIService {EXTERNAL_METRICS}), which KEDA needs to scale a model. {ONE}, so Tenir installs no KEDA beside it. Have the autoscalers that use it go by something else and delete that APIService, and Tenir installs KEDA. Or install a KEDA for them all, and Tenir uses that one",
                    service.0, service.1
                )),
            };
        };
        let namespace = &first.namespace;
        let Some(version) = first.version(&SCALER).filter(|v| parts(v).is_some()) else {
            return There::Unusable(format!(
                "the cluster has a KEDA in namespace {namespace} whose image does not say its version, {}, and Tenir needs KEDA {OLDEST_KEDA} or later. Give its Deployment the label app.kubernetes.io/version",
                first.images.join(", ")
            ));
        };
        let which = format!("the cluster has KEDA {version}, in namespace {namespace}");
        if newer(OLDEST_KEDA, &version) {
            return There::Unusable(format!(
                "{which}, and Tenir needs {OLDEST_KEDA} or later, the first that can tell a number that is missing from a zero. Upgrade it, and Tenir uses it"
            ));
        }
        if !self.there(SCALED_KIND) || !self.serves("keda.sh", "v1alpha1") {
            return There::Unusable(format!(
                "{which}, and it does not serve ScaledObject in keda.sh/v1alpha1, which scales a model. Apply its kinds. Tenir then uses it"
            ));
        }
        let Some(Answers { service, .. }) = &self.external else {
            return There::Unusable(format!(
                "{which}, without its metrics server: nothing answers for the cluster's external metrics (APIService {EXTERNAL_METRICS}), so it scales nothing. Install that part of it. Tenir then uses it"
            ));
        };
        // An adapter of someone else's may be in KEDA's own namespace, so what
        // counts is what runs behind the Service.
        let behind: Vec<&Runs> = self
            .deployments
            .iter()
            .filter(|d| self.answers(d, &BTreeSet::from([service])))
            .collect();
        let Some(answering) = behind.iter().find(|d| d.is(&SCALER_ANSWERS)) else {
            return There::Unusable(if behind.is_empty() && &service.0 == namespace {
                format!(
                    "{which}, and no Deployment is behind the Service {}/{}, which has to answer for the cluster's external metrics (APIService {EXTERNAL_METRICS}), so it scales nothing. Start its metrics server. Tenir then uses it",
                    service.0, service.1
                )
            } else {
                format!(
                    "{which}, and the Service {}/{} answers for the cluster's external metrics (APIService {EXTERNAL_METRICS}) in its place, so it scales nothing. {ONE}. Give that APIService back to KEDA. Tenir then uses it",
                    service.0, service.1
                )
            });
        };
        if !first.watches.is_empty()
            && !first
                .watches
                .iter()
                .any(|w| w.starts_with(MODELS_NAMESPACES))
        {
            return There::Unusable(format!(
                "{which}, and it watches only {}, where no model is. Have it watch every namespace, or those of the models too, {MODELS_NAMESPACES}<team>. Tenir then uses it",
                first.watches.join(", ")
            ));
        }
        if let Some(why) = down(&[first, answering]) {
            return There::Unusable(format!(
                "{which}, which Tenir would use, and {why}. Repair it: Tenir goes on once it runs"
            ));
        }
        There::Usable {
            version,
            namespace: namespace.clone(),
        }
    }

    /// No KEDA runs. Where others have ScaledObjects, one is only away, and
    /// Tenir's would take its place.
    fn keda_away(&self) -> There {
        match &self.scaled {
            Served::Read(names) => names
                .iter()
                .find(|name| !name.starts_with(MODELS_NAMESPACES))
                .map_or(There::Nothing, |name| {
                    There::Unusable(format!(
                        "the cluster has ScaledObjects that are not of Tenir's models, such as {name}, and no KEDA runs that scales them, so start that KEDA again, which Tenir then uses, or delete them, and Tenir installs its own"
                    ))
                }),
            Served::Unread(why) => There::Unusable(format!(
                "the cluster has the kinds of a KEDA, and whether one is only away could not be read from its ScaledObjects ({why}), so Tenir installs none"
            )),
        }
    }

    /// Nothing of KServe runs. A kind of a model's router that is there and
    /// not served in the version that Tenir writes is in the way of a KServe,
    /// whoever brought it: Tenir's label on it does not say that nobody uses
    /// it in the version that it has.
    fn kinds_in_the_way(&self, wanted: &str) -> There {
        let other: Vec<String> = ROUTER_KINDS
            .iter()
            .filter_map(|(name, version)| {
                let kind = self.router.iter().find(|k| k.name == *name)?;
                (!kind.serves.iter().any(|v| v == version)).then(|| {
                    format!(
                        "{name}, served in {} and not in {version}",
                        if kind.serves.is_empty() {
                            "no version".to_owned()
                        } else {
                            kind.serves.join(", ")
                        }
                    )
                })
            })
            .collect();
        if other.is_empty() {
            return There::Nothing;
        }
        There::Unusable(format!(
            "the cluster has {}. KServe {wanted} needs that version, and Tenir does not change a kind that others may use in another. Bring it to a release that serves it. Tenir then installs KServe",
            other.join(", and ")
        ))
    }

    /// The kinds of a model's router that are not Tenir's.
    fn router_kinds(&self) -> Vec<String> {
        ROUTER_KINDS
            .iter()
            .filter_map(|(name, _)| self.router.iter().find(|k| k.name == *name))
            .filter(|kind| !kind.tenirs)
            .map(|kind| kind.name.clone())
            .collect()
    }

    /// What goes with a KServe that someone removes, as the end of a
    /// sentence, or nothing where it serves nothing.
    fn taken_away(&self) -> String {
        let mut names = Vec::new();
        for served in [&self.models, &self.others] {
            match served {
                Served::Read(found) => names.extend(found.iter().map(String::as_str)),
                Served::Unread(_) => {
                    return ", which takes away every model and service that it serves, and Tenir could not read which these are".to_owned();
                }
            }
        }
        const MOST: usize = 5;
        match names.len() {
            0 => String::new(),
            1..=MOST => format!(", which takes away what it serves: {}", names.join(", ")),
            all => format!(
                ", which takes away what it serves: {}, and {} more",
                names[..MOST].join(", "),
                all - MOST
            ),
        }
    }
}

/// The numbers of a release such as `v0.22.0`.
fn parts(version: &str) -> Option<Vec<u64>> {
    let core = version.trim_start_matches('v').split(['-', '+']).next()?;
    core.split('.').map(|n| n.parse().ok()).collect()
}

/// Whether release `found`, such as `v0.22.0`, comes after `wanted`.
fn newer(found: &str, wanted: &str) -> bool {
    match (parts(found), parts(wanted)) {
        (Some(found), Some(wanted)) => found > wanted,
        _ => false,
    }
}

/// How cert-manager and KServe name their webhooks, whatever the
/// configuration that holds one is called.
const CERT_MANAGER_WEBHOOK: &str = "webhook.cert-manager.io";
const KSERVE_WEBHOOK: &str = "kserve-webhook-server";
/// The webhooks of KServe's controller for language models.
const LANGUAGE_WEBHOOK: &str = "llminferenceservice.kserve-webhook-server";
/// KServe's settings, in its namespace.
const SETTINGS: &str = "inferenceservice-config";

fn any_tenirs(configured: &[&Webhooks], running: &[&Runs]) -> bool {
    configured.iter().any(|w| w.object.tenirs) || running.iter().any(|d| d.object.tenirs)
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
    let kinds: BTreeSet<String> = reader
        .list_metadata::<CustomResourceDefinition>(&all)
        .await
        .map_err(failed("its kinds"))?
        .items
        .iter()
        .filter_map(|crd| crd.metadata.name.clone())
        .collect();
    let mut router = Vec::new();
    for (kind, _) in ROUTER_KINDS {
        if kinds.contains(kind)
            && let Some(crd) = reader
                .get::<CustomResourceDefinition>(kind)
                .await
                .map_err(failed("its kinds"))?
        {
            router.push(router_kind(&crd));
        }
    }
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
        router,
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
    found.external = external(reader)
        .await
        .map_err(failed("who answers for its external metrics"))?;
    let mut called: BTreeSet<At> = [CERT_MANAGER_WEBHOOK, KSERVE_WEBHOOK]
        .iter()
        .flat_map(|part| found.called(part))
        .cloned()
        .collect();
    called.extend(found.answers_for_keda().cloned());
    for at in called {
        let selector = reader
            .get_in::<Service>(&at.0, &at.1)
            .await
            .map_err(failed("the Services that answer its API server"))?
            .and_then(|service| service.spec?.selector);
        if let Some(selector) = selector {
            found.services.insert(at, selector);
        }
    }
    found.deployments = deployments(reader, &found)
        .await
        .map_err(failed("its Deployments"))?;
    of_kserve(reader, &mut found)
        .await
        .map_err(failed("KServe's settings"))?;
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
    let kind = ApiResource::from_gvk(&GroupVersionKind::gvk(
        "argoproj.io",
        "v1alpha1",
        "Application",
    ));
    let mut no_application = Vec::new();
    for application in &asked.applications {
        let found = reader
            .get_dynamic(&kind, Some(&application.namespace), &application.name)
            .await
            .map_err(failed("Argo CD's applications"))?;
        if found.is_none() {
            no_application.push(application.name.clone());
        }
    }
    let mut namespaces = Vec::new();
    for name in OWN_NAMESPACES {
        let found = reader
            .get::<Namespace>(name)
            .await
            .map_err(failed("its namespaces"))?;
        if found.is_some_and(|namespace| !tenirs(&namespace.metadata)) {
            namespaces.push(name.to_owned());
        }
    }
    if found.there(MODELS_KIND) {
        let version = kserve_version(&found);
        found.models = served(reader, KSERVE_GROUP, &version, "LLMInferenceService").await;
    }
    if found.there(SERVICES_KIND) {
        found.others = served(reader, KSERVE_GROUP, "v1beta1", "InferenceService").await;
    }
    if found.there(SCALED_KIND) {
        found.scaled = served(reader, "keda.sh", "v1alpha1", "ScaledObject").await;
    }
    Ok(Seen {
        cert_manager: found.manager(),
        kserve: found.kserve(&asked.kserve),
        keda: found.keda(),
        router_kinds: found.router_kinds(),
        default_storage_class,
        no_application,
        unpinned: Vec::new(),
        namespaces,
        served: found.models,
        scaled: found.scaled,
    })
}

/// Who answers for the cluster's external metrics, if anyone does.
async fn external(reader: &Reader) -> Result<Option<Answers>, Error> {
    let kind = ApiResource::from_gvk(&GroupVersionKind::gvk(
        "apiregistration.k8s.io",
        "v1",
        "APIService",
    ));
    let found = reader.get_dynamic(&kind, None, EXTERNAL_METRICS).await?;
    Ok(found.map(|service| {
        let of = |field: &str| {
            service.data["spec"]["service"][field]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        };
        Answers {
            tenirs: tenirs(&service.metadata),
            service: (of("namespace"), of("name")),
        }
    }))
}

/// The Deployments to look for a cert-manager, a KServe and a KEDA among: those
/// of the namespaces the webhooks of the first two call, and every one where the
/// kinds of either are there and no webhook says where it runs. Where KEDA's
/// kinds are there, those of the namespace whose Service answers for the external
/// metrics, and in every namespace only those that its name or its chart's label
/// finds. KEDA's own webhooks are left out of an install too often to go by.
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
            .flat_map(|w| w.calls(webhook).map(|(namespace, _)| namespace.clone()))
            .collect();
        everywhere |= at.is_empty() && kinds.iter().any(|kind| found.there(kind));
        namespaces.extend(at);
    }
    let mut listed = Vec::new();
    if everywhere {
        listed.extend(reader.list::<Deployment>(&all).await?.items);
    } else {
        namespaces.extend(found.answers_for_keda().map(|at| at.0.clone()));
        for namespace in &namespaces {
            listed.extend(reader.list_in::<Deployment>(namespace, &all).await?.items);
        }
        if found.keda_kinds() {
            let name = format!("metadata.name={}", SCALER.name);
            listed.extend(
                reader
                    .list::<Deployment>(&all.clone().fields(&name))
                    .await?
                    .items,
            );
            for (key, value) in SCALER.labels {
                let label = format!("{key}={value}");
                listed.extend(
                    reader
                        .list::<Deployment>(&all.clone().labels(&label))
                        .await?
                        .items,
                );
            }
        }
    }
    let mut seen = BTreeSet::new();
    Ok(listed
        .iter()
        .map(runs)
        .filter(|d| seen.insert(d.at()))
        .collect())
}

/// What a KServe is set to. The keeper gets the right to read the preset
/// only with a platform that serves models, so a preset that it may not read
/// yet is left out. Every other read that fails is an error: a KServe is
/// never judged on settings that nobody saw.
async fn of_kserve(reader: &Reader, found: &mut Read) -> Result<(), Error> {
    let namespaces: BTreeSet<String> = found
        .running(&LANGUAGE, Some(LANGUAGE_WEBHOOK))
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
        match reader.get_dynamic(&presets, Some(&namespace), PRESET).await {
            Ok(preset) => {
                found.preset.insert(namespace.clone(), preset.is_some());
            }
            Err(Error::Kube(kube::Error::Api(status))) if status.code == 403 => {}
            Err(e) => return Err(e),
        }
        if let Some(settings) = reader.get_in::<ConfigMap>(&namespace, SETTINGS).await?
            && serves_tls(&settings)
        {
            found.tls.insert(namespace);
        }
    }
    Ok(())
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

/// The objects of `kind`, on the whole cluster. The names alone are
/// asked for: what is someone else's may hold a secret in its spec.
async fn served(reader: &Reader, group: &str, version: &str, kind: &str) -> Served {
    let models = ApiResource::from_gvk(&GroupVersionKind::gvk(group, version, kind));
    match reader
        .list_metadata_dynamic(&models, &ListParams::default())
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

    fn webhook(name: &str, webhook: &str, service: (&str, &str)) -> Webhooks {
        Webhooks {
            object: Named {
                name: name.to_owned(),
                tenirs: false,
            },
            webhooks: vec![(
                webhook.to_owned(),
                Some((service.0.to_owned(), service.1.to_owned())),
            )],
        }
    }

    /// The router's kinds as someone else brings them, each in the version
    /// that Tenir writes.
    fn router() -> Vec<RouterKind> {
        ROUTER_KINDS
            .iter()
            .map(|(name, version)| RouterKind {
                name: name.to_string(),
                tenirs: false,
                serves: vec![version.to_string()],
            })
            .collect()
    }

    /// cert-manager at `version` in `certs`, with its kinds.
    fn cert_manager(version: &str) -> Read {
        Read {
            kinds: CERT_MANAGER_KINDS.map(str::to_owned).into(),
            groups: BTreeMap::from([("cert-manager.io".to_owned(), vec!["v1".to_owned()])]),
            webhooks: vec![webhook(
                "acme-webhook",
                "webhook.cert-manager.io",
                ("certs", "acme-webhook"),
            )],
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
                .chain(ROUTER_KINDS.iter().map(|(name, _)| *name))
                .map(str::to_owned)
                .collect(),
            router: router(),
            webhooks: vec![webhook(
                "llminferenceservice.serving.kserve.io",
                "llminferenceservice.kserve-webhook-server.v1alpha2.validator",
                ("kserve", "llmisvc-webhook-server-service"),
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

    fn labelled(labels: &[(&str, &str)]) -> BTreeMap<String, String> {
        labels
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn unusable(there: There) -> String {
        match there {
            There::Unusable(why) => why,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn kinds_that_nothing_runs_are_what_a_removed_one_left() {
        assert_eq!(Read::default().manager(), There::Nothing);
        assert_eq!(Read::default().kserve(KSERVE), There::Nothing);
        let left = |mut read: Read| {
            read.webhooks.clear();
            read.deployments.clear();
            read
        };
        assert_eq!(left(cert_manager("v1.21.4")).manager(), There::Nothing);
        assert_eq!(left(kserve(KSERVE)).kserve(KSERVE), There::Nothing);
        // A Deployment of something else is none of them.
        let mut other = left(cert_manager("v1.21.4"));
        other.deployments = vec![deployment(
            "certs",
            "approver",
            "quay.io/jetstack/cert-manager-approver-policy:v0.1.0",
            1,
        )];
        assert_eq!(other.manager(), There::Nothing);
    }

    #[test]
    fn a_cert_manager_of_any_version_is_used_while_it_serves_v1_and_runs() {
        assert_eq!(
            cert_manager("v1.12.0").manager(),
            There::Usable {
                version: "v1.12.0".into(),
                namespace: "certs".into()
            }
        );
        let mut old = cert_manager("v0.16.1");
        old.groups
            .insert("cert-manager.io".into(), vec!["v1alpha2".into()]);
        let why = unusable(old.manager());
        assert!(
            why.contains("cert-manager v0.16.1, in namespace certs") && why.contains("Upgrade it"),
            "{why}"
        );
        let mut down = cert_manager("v1.12.0");
        down.deployments[1].ready = 0;
        let why = unusable(down.manager());
        assert!(
            why.contains("Deployment certs/acme-webhook has 0 of 1 pods ready"),
            "{why}"
        );
    }

    #[test]
    fn a_cert_manager_without_its_controller_is_broken() {
        let mut read = cert_manager("v1.12.0");
        read.deployments.remove(0);
        let why = unusable(read.manager());
        assert!(
            why.ends_with(
                "cert-manager v1.12.0 in namespace certs has no controller running, so it issues no certificate. Start it"
            ),
            "{why}"
        );
    }

    /// A chart may rename its Deployments, and a mirror its images. What
    /// stays is the Service that the webhook calls, and the chart's labels.
    #[test]
    fn a_renamed_cert_manager_from_a_mirror_is_found_by_its_service_and_its_labels() {
        let mut read = cert_manager("v1.12.0");
        let image = "registry.acme.example/mirror/0a1b:v1.12.0";
        let mut controller = deployment("certs", "tls-a", image, 1);
        controller.labels = labelled(&[
            ("app.kubernetes.io/name", "cert-manager"),
            ("app.kubernetes.io/component", "controller"),
        ]);
        let mut answers = deployment("certs", "tls-b", image, 1);
        answers.pods = labelled(&[("app", "tls-b"), ("tier", "edge")]);
        read.deployments = vec![controller, answers];
        // Without its Service, nothing says what answers the webhook.
        assert!(matches!(read.manager(), There::Unusable(_)));
        read.services = BTreeMap::from([(
            ("certs".to_owned(), "acme-webhook".to_owned()),
            labelled(&[("app", "tls-b")]),
        )]);
        assert_eq!(
            read.manager(),
            There::Usable {
                version: "v1.12.0".into(),
                namespace: "certs".into()
            }
        );
        // Its chart's labels are what tells the controller.
        read.deployments[0].labels.clear();
        let why = unusable(read.manager());
        assert!(why.contains("has no controller running"), "{why}");
    }

    #[test]
    fn a_renamed_kserve_from_a_mirror_is_found_by_its_service_and_its_labels() {
        let mut read = kserve(KSERVE);
        let image = "registry.acme.example/mirror/2c3d:v0.21.0";
        read.deployments = vec![deployment("kserve", "models", image, 1)];
        assert!(matches!(read.kserve(KSERVE), There::Unusable(_)));
        let usable = There::Usable {
            version: KSERVE.into(),
            namespace: "kserve".into(),
        };
        let mut by_label = read.clone();
        by_label.deployments[0].labels =
            labelled(&[("control-plane", "llmisvc-controller-manager")]);
        assert_eq!(by_label.kserve(KSERVE), usable);
        read.deployments[0].pods = labelled(&[("app", "models")]);
        read.services = BTreeMap::from([(
            (
                "kserve".to_owned(),
                "llmisvc-webhook-server-service".to_owned(),
            ),
            labelled(&[("app", "models")]),
        )]);
        assert_eq!(read.kserve(KSERVE), usable);
    }

    #[test]
    fn a_webhook_whose_deployment_is_not_found_is_never_to_be_deleted() {
        let mut certs = cert_manager("v1.12.0");
        certs.deployments.clear();
        let mut alone = cert_manager("v1.12.0");
        alone.deployments.remove(1);
        let mut models = kserve(KSERVE);
        models.deployments.clear();
        for (there, says) in [
            (
                certs.manager(),
                "the webhook configuration acme-webhook of a cert-manager",
            ),
            (
                alone.manager(),
                "it calls the Service certs/acme-webhook, and Tenir finds no Deployment behind that",
            ),
            (
                models.kserve(KSERVE),
                "the webhook configuration llminferenceservice.serving.kserve.io of a KServe",
            ),
        ] {
            let why = unusable(there);
            assert!(why.contains(says), "{why}");
            assert!(why.contains("Tenir cannot tell what serves it"), "{why}");
            assert!(!why.contains("delete") && !why.contains("emove"), "{why}");
        }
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
                    read.webhooks = vec![webhook(
                        "inferenceservice.serving.kserve.io",
                        "inferenceservice.kserve-webhook-server.validator",
                        ("kserve", "kserve-webhook-server-service"),
                    )];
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
                why.contains("Upgrade it to v0.21.0 with its controller for language models, and Tenir uses it. Or remove it"),
                "{why}"
            );
        }
    }

    #[test]
    fn a_kserve_newer_than_tenir_s_waits_for_a_release_of_tenir() {
        for (found, newer) in [
            ("v0.22.0", true),
            ("v1.0.0", true),
            ("v0.21.1", true),
            ("v0.20.9", false),
            ("v0.9.0", false),
        ] {
            let why = unusable(kserve(found).kserve(KSERVE));
            assert_eq!(
                why.contains(&format!(
                    "Leave it at {found}: models start with a release of Tenir that works with it"
                )),
                newer,
                "{why}"
            );
            assert_eq!(
                why.contains("Upgrade it to v0.21.0") && why.contains("remove it"),
                !newer,
                "{why}"
            );
        }
    }

    #[test]
    fn removing_a_kserve_names_what_goes_with_it() {
        let mut read = kserve("v0.20.0");
        let why = unusable(read.kserve(KSERVE));
        assert!(why.ends_with("and Tenir installs its own"), "{why}");
        read.models = Served::Read(vec!["research/chat".into()]);
        read.others = Served::Read(vec!["vision/ocr".into()]);
        let why = unusable(read.kserve(KSERVE));
        assert!(
            why.ends_with(
                "Tenir needs KServe v0.21.0. Upgrade it to v0.21.0 with its controller for language models, and Tenir uses it. Or remove it, and Tenir installs its own, which takes away what it serves: research/chat, vision/ocr"
            ),
            "{why}"
        );
        read.others = Served::Read((0..6).map(|n| format!("vision/{n}")).collect());
        let why = unusable(read.kserve(KSERVE));
        assert!(why.ends_with("vision/3, and 2 more"), "{why}");
        read.others = Served::Unread("403 Forbidden".into());
        let why = unusable(read.kserve(KSERVE));
        assert!(
            why.contains("takes away every model and service that it serves"),
            "{why}"
        );
    }

    #[test]
    fn a_kserve_that_cannot_serve_tenir_s_models_says_what_it_lacks() {
        let with = |change: fn(&mut Read)| {
            let mut read = kserve(KSERVE);
            change(&mut read);
            unusable(read.kserve(KSERVE))
        };
        let why = with(|r| {
            r.router
                .retain(|k| k.name != "inferenceobjectives.llm-d.ai");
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

    /// A KEDA as its chart brings it, in the namespace `scaling`.
    fn keda(version: &str) -> Read {
        Read {
            kinds: KEDA_KINDS.map(str::to_owned).into(),
            groups: BTreeMap::from([("keda.sh".to_owned(), vec!["v1alpha1".to_owned()])]),
            deployments: vec![
                deployment(
                    "scaling",
                    "keda-operator",
                    &format!("ghcr.io/kedacore/keda:{version}"),
                    1,
                ),
                Runs {
                    pods: labelled(&[("app", "keda-operator-metrics-apiserver")]),
                    ..deployment(
                        "scaling",
                        "keda-operator-metrics-apiserver",
                        &format!("ghcr.io/kedacore/keda-metrics-apiserver:{version}"),
                        1,
                    )
                },
            ],
            external: Some(Answers {
                tenirs: false,
                service: ("scaling".into(), "keda-operator-metrics-apiserver".into()),
            }),
            services: BTreeMap::from([(
                ("scaling".into(), "keda-operator-metrics-apiserver".into()),
                labelled(&[("app", "keda-operator-metrics-apiserver")]),
            )]),
            ..Read::default()
        }
    }

    #[test]
    fn a_keda_is_used_from_the_first_that_tells_a_missing_number_from_a_zero() {
        for version in ["2.8.0", "2.17.2", "v2.20.2", "2.21.0"] {
            assert_eq!(
                keda(version).keda(),
                There::Usable {
                    version: version.into(),
                    namespace: "scaling".into(),
                }
            );
        }
        let why = unusable(keda("2.7.1").keda());
        assert!(
            why.contains("KEDA 2.7.1, in namespace scaling, and Tenir needs 2.8.0 or later"),
            "{why}"
        );
        // A mirror's image by its digest alone says no version.
        let mut read = keda("2.17.2");
        read.deployments[0].images = vec!["registry.example.com/keda@sha256:00".into()];
        assert!(unusable(read.keda()).contains("does not say its version"));
        read.deployments[0].labels = labelled(&[("app.kubernetes.io/version", "2.17.2")]);
        assert!(matches!(read.keda(), There::Usable { .. }));
        // The kinds alone are what a removed one left.
        let mut read = keda("2.17.2");
        read.deployments.clear();
        read.external = None;
        assert_eq!(read.keda(), There::Nothing);
        read.scaled = Served::Read(vec!["tenir-models-support/chat".into()]);
        assert_eq!(read.keda(), There::Nothing);
        // What others have scaled waits for a KEDA that is away.
        read.scaled = Served::Read(vec!["shop/cart".into(), "tenir-models-support/chat".into()]);
        let why = unusable(read.keda());
        assert!(
            why.contains("such as shop/cart, and no KEDA runs that scales them"),
            "{why}"
        );
        read.scaled = Served::Unread("refused".into());
        assert!(unusable(read.keda()).contains("could not be read"));
    }

    #[test]
    fn one_alone_answers_for_the_external_metrics() {
        // An adapter of someone else's, without a KEDA and beside one.
        let adapter = Some(Answers {
            tenirs: false,
            service: ("monitoring".into(), "prometheus-adapter".into()),
        });
        let mut read = Read {
            external: adapter.clone(),
            ..Read::default()
        };
        let why = unusable(read.keda());
        assert!(
            why.starts_with("the Service monitoring/prometheus-adapter answers for the cluster's external metrics (APIService v1beta1.external.metrics.k8s.io)")
                && why.contains("Tenir installs no KEDA beside it"),
            "{why}"
        );
        read = keda("2.17.2");
        read.external = adapter;
        let why = unusable(read.keda());
        assert!(
            why.contains("the Service monitoring/prometheus-adapter answers")
                && why.contains("so it scales nothing"),
            "{why}"
        );
        read.external = None;
        assert!(unusable(read.keda()).contains("without its metrics server"));
        // The adapter in KEDA's own namespace, beside its operator.
        let mut read = keda("2.17.2");
        let at = ("scaling".to_owned(), "prometheus-adapter".to_owned());
        read.external.as_mut().unwrap().service = at.clone();
        let why = unusable(read.keda());
        assert!(
            why.contains("no Deployment is behind the Service scaling/prometheus-adapter"),
            "{why}"
        );
        let pods = labelled(&[("app", "prometheus-adapter")]);
        read.services.insert(at, pods.clone());
        read.deployments.push(Runs {
            pods,
            ..deployment("scaling", "prometheus-adapter", "example.com/adapter:v1", 1)
        });
        let why = unusable(read.keda());
        assert!(
            why.contains("the Service scaling/prometheus-adapter answers")
                && why.contains("in its place, so it scales nothing"),
            "{why}"
        );
    }

    #[test]
    fn a_keda_that_cannot_scale_tenir_s_models_says_what_it_lacks() {
        let with = |change: fn(&mut Read)| {
            let mut read = keda("2.17.2");
            change(&mut read);
            read.keda()
        };
        let why = unusable(with(|r| r.groups.clear()));
        assert!(
            why.contains("does not serve ScaledObject in keda.sh/v1alpha1"),
            "{why}"
        );
        let why = unusable(with(|r| {
            r.deployments[0].watches = vec!["shop".into(), "search".into()];
        }));
        assert!(why.contains("it watches only shop, search"), "{why}");
        assert!(matches!(
            with(|r| r.deployments[0].watches = vec!["tenir-models-support".into()]),
            There::Usable { .. }
        ));
        for part in 0..2 {
            let mut read = keda("2.17.2");
            read.deployments[part].ready = 0;
            let why = unusable(read.keda());
            assert!(why.contains("has 0 of 1 pods ready"), "{why}");
        }
        // Tenir's own, whole or while it leaves.
        assert_eq!(
            with(|r| r.deployments[0].object.tenirs = true),
            There::Tenirs
        );
        assert_eq!(
            with(|r| {
                r.deployments.clear();
                r.external.as_mut().unwrap().tenirs = true;
            }),
            There::Tenirs
        );
        let set: Deployment = serde_json::from_value(json!({
            "metadata": { "name": "keda-operator", "namespace": "scaling" },
            "spec": { "selector": {}, "template": { "spec": { "containers": [{
                "name": "keda-operator",
                "env": [{ "name": "WATCH_NAMESPACE", "value": "shop, search" }],
            }] } } },
        }))
        .unwrap();
        assert_eq!(runs(&set).watches, ["shop", "search"]);
    }

    #[test]
    fn what_argo_cd_applied_for_tenir_is_tenir_s_own() {
        let mut read = cert_manager("v1.21.4");
        read.deployments[0].object.tenirs = true;
        assert_eq!(read.manager(), There::Tenirs);
        let mut read = kserve(KSERVE);
        read.webhooks[0].object.tenirs = true;
        assert_eq!(read.kserve(KSERVE), There::Tenirs);
        let meta = |key: &str, field: &str, value: &str| -> ObjectMeta {
            serde_json::from_value(json!({ field: { key: value } })).unwrap()
        };
        let id = "argocd.argoproj.io/tracking-id";
        for (meta, own) in [
            (
                meta(id, "annotations", "tenir-serving:apps/Deployment:kserve/x"),
                true,
            ),
            (
                meta(id, "annotations", "tenir-serving-b:apps/Deployment:a/x"),
                false,
            ),
            (
                meta("app.kubernetes.io/instance", "labels", "tenir-serving"),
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

    /// The kinds as Tenir's own pack renders them, read back as the cluster
    /// gives them. Argo CD applies them and marks neither of them.
    #[test]
    fn the_router_s_kinds_are_named_unless_tenir_brought_them() {
        let bare = |name: &str, labels: serde_json::Value| -> CustomResourceDefinition {
            serde_json::from_value(json!({
                "metadata": { "name": name, "labels": labels },
                "spec": {
                    "group": "example.com",
                    "names": { "kind": "Example", "plural": "examples" },
                    "scope": "Namespaced",
                    "versions": [
                        { "name": "v1", "served": true, "storage": true },
                        { "name": "v1beta1", "served": false, "storage": false },
                    ],
                },
            }))
            .unwrap()
        };
        let mut read = Read {
            router: ROUTER_KINDS
                .iter()
                .map(|(name, _)| router_kind(&bare(name, json!({}))))
                .collect(),
            ..Read::default()
        };
        assert_eq!(read.router[0].serves, ["v1"]);
        assert_eq!(
            read.router_kinds(),
            [
                "inferenceobjectives.llm-d.ai",
                "inferencepools.inference.networking.k8s.io"
            ]
        );
        let pack = include_str!("../../../packs/kserve/templates/inference-kinds.yaml");
        for (at, (name, _)) in ROUTER_KINDS.iter().enumerate() {
            let object = pack
                .split("\n---\n")
                .find(|object| object.contains(&format!("\n  name: {name}\nspec:")))
                .unwrap();
            let (key, value) = OWN_KIND;
            assert!(
                object.contains(&format!("\n  labels:\n    {key}: {value}\n")),
                "{name} carries Tenir's label"
            );
            read.router[at] = router_kind(&bare(name, json!({ key: value })));
        }
        assert_eq!(read.router_kinds(), Vec::<String>::new());
    }

    #[test]
    fn a_router_s_kind_in_another_version_is_in_the_way_of_a_kserve() {
        let mut read = Read {
            router: router(),
            ..Read::default()
        };
        assert_eq!(read.kserve(KSERVE), There::Nothing);
        read.router[1].serves = vec!["v1alpha2".into()];
        let why = unusable(read.kserve(KSERVE));
        assert!(
            why.contains(
                "inferencepools.inference.networking.k8s.io, served in v1alpha2 and not in v1"
            ),
            "{why}"
        );
        // Tenir's label on it says nothing of who uses it in that version.
        read.router[1].tenirs = true;
        assert_eq!(unusable(read.kserve(KSERVE)), why);
        read.router[1].serves.push("v1".into());
        assert_eq!(read.kserve(KSERVE), There::Nothing);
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
