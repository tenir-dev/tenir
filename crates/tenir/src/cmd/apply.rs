// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The apply of `tenir install`'s manifests, through the person's own
//! kubeconfig and context, as `kubectl apply --server-side
//! --force-conflicts` does: server-side, as the field manager `tenir`,
//! forced. Namespaces and resource definitions go first; then, once every
//! definition in the manifests is `Established`, the Secrets, and last the
//! rest, in the order printed: no pod starts before the Secrets it mounts,
//! which the kubelet would show an already running pod only later. An object that is as the manifests say is left unchanged, so a
//! second apply changes nothing.
//!
//! A Secret that is on the cluster already is left as it is. The manifests
//! hold placeholders for the keeper's credentials, and applying one again
//! would put the placeholder back over the real value.
//!
//! This is the person's right, through their credentials. The keeper's
//! writer in tenir-cluster, held to Tenir's own namespaces, is not used.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::Context;
use k8s_openapi::api::core::v1::Secret;
use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;
use kube::api::{Api, DynamicObject, Patch, PatchParams};
use kube::config::{KubeConfigOptions, Kubeconfig};
use kube::core::GroupVersionKind;
use kube::discovery::{ApiCapabilities, ApiResource, Scope};
use kube::{Client, Config};
use serde::Serialize;
use serde_json::Value;

/// The field manager of every object the apply writes.
pub const FIELD_MANAGER: &str = "tenir";

/// How long the apply waits for the resource definitions, unless told.
pub const WAIT: Duration = Duration::from_secs(120);

/// A client for the cluster of `context`, from `kubeconfig` or, without it,
/// from `$KUBECONFIG` or `~/.kube/config` as kubectl reads them; and the
/// cluster's address.
pub async fn client(kubeconfig: Option<&Path>, context: &str) -> anyhow::Result<(Client, String)> {
    tenir_cluster::tls();
    let options = KubeConfigOptions {
        context: Some(context.to_owned()),
        ..KubeConfigOptions::default()
    };
    let config = match kubeconfig {
        Some(path) => {
            let read = Kubeconfig::read_from(path)
                .with_context(|| format!("reading the kubeconfig {}", path.display()))?;
            Config::from_custom_kubeconfig(read, &options).await
        }
        None => Config::from_kubeconfig(&options).await,
    }
    .with_context(|| format!("the context {context} of the kubeconfig"))?;
    let server = config.cluster_url.to_string();
    Ok((
        Client::try_from(config).context("a client for the cluster")?,
        server,
    ))
}

/// What one apply did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Applied {
    pub objects: usize,
    /// Created, or changed to what the manifests say.
    pub applied: usize,
    /// As the manifests say already.
    pub unchanged: usize,
    /// Secrets on the cluster already, left as they are, as `Secret
    /// <namespace>/<name>`.
    pub kept: Vec<String>,
    /// The resource definitions waited for.
    pub definitions: usize,
    pub waited_ms: u128,
}

/// `Kind namespace/name`, or `Kind name` for a cluster-wide object.
fn label(object: &Value) -> String {
    let kind = object["kind"].as_str().unwrap_or("?");
    let name = object["metadata"]["name"].as_str().unwrap_or("?");
    match object["metadata"]["namespace"].as_str() {
        Some(namespace) => format!("{kind} {namespace}/{name}"),
        None => format!("{kind} {name}"),
    }
}

fn first(object: &Value) -> bool {
    matches!(
        object["kind"].as_str(),
        Some("Namespace" | "CustomResourceDefinition")
    )
}

fn secret(object: &Value) -> bool {
    object["kind"] == "Secret" && object["apiVersion"] == "v1"
}

/// The manifests' objects, in the order printed.
pub fn objects(manifests: &str) -> anyhow::Result<Vec<Value>> {
    let documents: Vec<Value> =
        serde_saphyr::from_multiple(manifests).context("reading the manifests")?;
    Ok(documents.into_iter().filter(Value::is_object).collect())
}

/// Applies `manifests` to the cluster of `client`, waiting up to `wait` for
/// their resource definitions.
pub async fn apply(client: &Client, manifests: &str, wait: Duration) -> anyhow::Result<Applied> {
    apply_objects(client, objects(manifests)?, &[], wait).await
}

/// Applies `objects` as [`apply`] applies the manifests': for a caller that
/// changes them first, such as one that puts the keeper's real Secrets in
/// place of the placeholders, so that the keeper starts on them. Each
/// Secret is applied only while the cluster has none of its name. Those of
/// `replacing` are applied with them, in place of what the cluster had.
pub async fn apply_objects(
    client: &Client,
    objects: Vec<Value>,
    replacing: &[Value],
    wait: Duration,
) -> anyhow::Result<Applied> {
    let definitions: Vec<String> = objects
        .iter()
        .filter(|o| o["kind"] == "CustomResourceDefinition")
        .filter_map(|o| o["metadata"]["name"].as_str().map(str::to_owned))
        .collect();
    let mut applied = Applied {
        objects: objects.len(),
        definitions: definitions.len(),
        ..Applied::default()
    };
    let mut kinds = Kinds::default();
    let (early, rest): (Vec<&Value>, Vec<&Value>) = objects.iter().partition(|o| first(o));
    pass(client, &early, &mut kinds, &mut applied).await?;
    let started = Instant::now();
    established(client, &definitions, wait).await?;
    applied.waited_ms = started.elapsed().as_millis();
    let (secrets, rest): (Vec<&Value>, Vec<&Value>) = rest.into_iter().partition(|o| secret(o));
    pass(client, &secrets, &mut kinds, &mut applied).await?;
    replace(client, replacing).await?;
    pass(client, &rest, &mut kinds, &mut applied).await?;
    Ok(applied)
}

/// Each Secret applied as Tenir's, in place of what the cluster had.
async fn replace(client: &Client, secrets: &[Value]) -> anyhow::Result<()> {
    for secret in secrets {
        let name = secret["metadata"]["name"].as_str().unwrap_or_default();
        let namespace = secret["metadata"]["namespace"].as_str().unwrap_or_default();
        let api: Api<Secret> = Api::namespaced(client.clone(), namespace);
        api.patch(
            name,
            &PatchParams::apply(FIELD_MANAGER).force(),
            &Patch::Apply(secret),
        )
        .await
        .with_context(|| format!("writing the Secret {namespace}/{name}"))?;
    }
    Ok(())
}

/// Deletes one object by its kind's resource, in the background, without
/// asking the cluster where the kind is served: `Ok(false)` when it was
/// not there, or its kind is not served.
pub async fn delete(
    client: &Client,
    api_version: &str,
    kind: &str,
    plural: &str,
    namespace: Option<&str>,
    name: &str,
) -> anyhow::Result<bool> {
    let (group, version) = api_version.split_once('/').unwrap_or(("", api_version));
    let resource =
        ApiResource::from_gvk_with_plural(&GroupVersionKind::gvk(group, version, kind), plural);
    let api: Api<DynamicObject> = match namespace {
        Some(namespace) => Api::namespaced_with(client.clone(), namespace, &resource),
        None => Api::all_with(client.clone(), &resource),
    };
    match api
        .delete(name, &kube::api::DeleteParams::background())
        .await
    {
        Ok(_) => Ok(true),
        Err(kube::Error::Api(status)) if status.code == 404 => Ok(false),
        Err(e) => Err(e).with_context(|| match namespace {
            Some(namespace) => format!("deleting the {kind} {namespace}/{name}"),
            None => format!("deleting the {kind} {name}"),
        }),
    }
}

/// Where each kind is served, as the cluster says.
#[derive(Default)]
struct Kinds(BTreeMap<String, (ApiResource, ApiCapabilities)>);

impl Kinds {
    async fn api(&mut self, client: &Client, object: &Value) -> anyhow::Result<Api<DynamicObject>> {
        let api_version = object["apiVersion"]
            .as_str()
            .with_context(|| format!("{} has no apiVersion", label(object)))?;
        let kind = object["kind"]
            .as_str()
            .with_context(|| format!("{} has no kind", label(object)))?;
        let key = format!("{api_version} {kind}");
        if !self.0.contains_key(&key) {
            let (group, version) = api_version.split_once('/').unwrap_or(("", api_version));
            let found =
                kube::discovery::pinned_kind(client, &GroupVersionKind::gvk(group, version, kind))
                    .await
                    .with_context(|| format!("the cluster serves no {kind} in {api_version}"))?;
            self.0.insert(key.clone(), found);
        }
        let (resource, capabilities) = &self.0[&key];
        Ok(match capabilities.scope {
            Scope::Namespaced => Api::namespaced_with(
                client.clone(),
                object["metadata"]["namespace"]
                    .as_str()
                    .unwrap_or("default"),
                resource,
            ),
            Scope::Cluster => Api::all_with(client.clone(), resource),
        })
    }
}

/// Applies each of `objects`; every failure is named, then the first ends
/// the apply.
async fn pass(
    client: &Client,
    objects: &[&Value],
    kinds: &mut Kinds,
    applied: &mut Applied,
) -> anyhow::Result<()> {
    let mut failed = Vec::new();
    for object in objects {
        if let Err(error) = one(client, object, kinds, applied).await {
            failed.push(format!("{}: {error:#}", label(object)));
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        anyhow::bail!(
            "{} of {} objects were not applied: {}",
            failed.len(),
            objects.len(),
            failed.join("; ")
        )
    }
}

async fn one(
    client: &Client,
    object: &Value,
    kinds: &mut Kinds,
    applied: &mut Applied,
) -> anyhow::Result<()> {
    let name = object["metadata"]["name"]
        .as_str()
        .context("it has no name")?;
    let api = kinds.api(client, object).await?;
    let before = api.get_opt(name).await.context("reading it")?;
    if secret(object) && before.is_some() {
        applied.kept.push(label(object));
        return Ok(());
    }
    let wanted: DynamicObject =
        serde_json::from_value(object.clone()).context("it is not an object")?;
    let after = api
        .patch(
            name,
            &PatchParams::apply(FIELD_MANAGER).force(),
            &Patch::Apply(&wanted),
        )
        .await
        .context("applying it")?;
    let version = |o: &DynamicObject| o.metadata.resource_version.clone();
    if before.as_ref().and_then(version).is_some()
        && before.as_ref().and_then(version) == version(&after)
    {
        applied.unchanged += 1;
    } else {
        applied.applied += 1;
    }
    Ok(())
}

/// Waits until each of the resource definitions `names` is `Established`.
async fn established(client: &Client, names: &[String], wait: Duration) -> anyhow::Result<()> {
    let api: Api<CustomResourceDefinition> = Api::all(client.clone());
    let started = Instant::now();
    for name in names {
        loop {
            let ready = api
                .get_opt(name)
                .await
                .with_context(|| format!("reading the resource definition {name}"))?
                .and_then(|definition| definition.status)
                .and_then(|status| status.conditions)
                .unwrap_or_default()
                .iter()
                .any(|c| c.type_ == "Established" && c.status == "True");
            if ready {
                break;
            }
            if started.elapsed() >= wait {
                anyhow::bail!(
                    "the resource definition {name} was not Established within {}s; nothing after the namespaces and definitions was applied",
                    wait.as_secs()
                );
            }
            tokio::time::sleep(Duration::from_millis(250).min(wait)).await;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

    use super::*;

    const MANIFESTS: &str = r"# A first apply of a cluster without Argo CD, in short.
---
apiVersion: v1
kind: ServiceAccount
metadata:
  name: tenir-keeper
  namespace: tenir-system
---
apiVersion: v1
kind: Namespace
metadata:
  name: tenir-system
---
apiVersion: apiextensions.k8s.io/v1
kind: CustomResourceDefinition
metadata:
  name: appprojects.argoproj.io
spec:
  group: argoproj.io
---
apiVersion: argoproj.io/v1alpha1
kind: AppProject
metadata:
  name: tenir-system
  namespace: argocd
---
apiVersion: v1
kind: Secret
metadata:
  name: tenir-github-app
  namespace: tenir-system
stringData:
  app-id: REPLACE-ME-the-GitHub-App-ID
";

    fn not_found() -> ResponseTemplate {
        ResponseTemplate::new(404).set_body_json(json!({
            "kind": "Status", "apiVersion": "v1", "metadata": {},
            "status": "Failure", "reason": "NotFound", "code": 404, "message": "not found",
        }))
    }

    fn resources(group_version: &str, list: &[(&str, &str, bool)]) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({
            "kind": "APIResourceList", "apiVersion": "v1", "groupVersion": group_version,
            "resources": list.iter().map(|(name, kind, namespaced)| json!({
                "name": name, "singularName": "", "namespaced": namespaced, "kind": kind,
                "verbs": ["create", "delete", "get", "list", "patch", "update", "watch"],
            })).collect::<Vec<_>>(),
        }))
    }

    /// What the cluster holds: each object's resource version, by path. Its
    /// resource definition is not `Established` for its first `pending`
    /// reads once it exists.
    #[derive(Clone, Default)]
    struct Cluster {
        versions: Arc<std::sync::Mutex<BTreeMap<String, u64>>>,
        next: Arc<AtomicUsize>,
        pending: usize,
        definition_reads: Arc<AtomicUsize>,
    }

    impl Cluster {
        fn new(pending: usize) -> Self {
            Self {
                pending,
                ..Self::default()
            }
        }

        fn read(&self, key: &str, version: u64) -> Value {
            let name = key.rsplit('/').next().unwrap_or_default();
            if !key.contains("/customresourcedefinitions/") {
                return json!({
                    "apiVersion": "v1", "kind": "Thing",
                    "metadata": { "name": name, "resourceVersion": version.to_string() },
                });
            }
            let read = self.definition_reads.fetch_add(1, Ordering::Relaxed);
            let status = if read < self.pending { "False" } else { "True" };
            json!({
                "apiVersion": "apiextensions.k8s.io/v1", "kind": "CustomResourceDefinition",
                "metadata": { "name": name, "resourceVersion": version.to_string() },
                "spec": { "group": "argoproj.io", "scope": "Namespaced",
                          "names": { "plural": "appprojects", "kind": "AppProject" }, "versions": [] },
                "status": { "conditions": [{ "type": "Established", "status": status }] },
            })
        }
    }

    /// The API server's reads and applies of objects: an apply of what is
    /// there already keeps its resource version, as Kubernetes does.
    impl Respond for Cluster {
        fn respond(&self, request: &Request) -> ResponseTemplate {
            let key = request.url.path().to_owned();
            let mut versions = self.versions.lock().expect("lock");
            match request.method.as_str() {
                "GET" => match versions.get(&key) {
                    Some(version) => {
                        ResponseTemplate::new(200).set_body_json(self.read(&key, *version))
                    }
                    None => not_found(),
                },
                "PATCH" => {
                    let version = *versions
                        .entry(key)
                        .or_insert_with(|| 100 + self.next.fetch_add(1, Ordering::Relaxed) as u64);
                    let mut body: Value =
                        serde_json::from_slice(&request.body).unwrap_or(json!({}));
                    body["metadata"]["resourceVersion"] = json!(version.to_string());
                    ResponseTemplate::new(200).set_body_json(body)
                }
                _ => ResponseTemplate::new(405),
            }
        }
    }

    const DEFINITION: &str =
        "/apis/apiextensions.k8s.io/v1/customresourcedefinitions/appprojects.argoproj.io";

    async fn api_server(cluster: &Cluster) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1"))
            .respond_with(resources(
                "v1",
                &[
                    ("namespaces", "Namespace", false),
                    ("serviceaccounts", "ServiceAccount", true),
                    ("secrets", "Secret", true),
                ],
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/apis/apiextensions.k8s.io/v1"))
            .respond_with(resources(
                "apiextensions.k8s.io/v1",
                &[(
                    "customresourcedefinitions",
                    "CustomResourceDefinition",
                    false,
                )],
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/apis/argoproj.io/v1alpha1"))
            .respond_with(resources(
                "argoproj.io/v1alpha1",
                &[("appprojects", "AppProject", true)],
            ))
            .mount(&server)
            .await;
        Mock::given(wiremock::matchers::any())
            .respond_with(cluster.clone())
            .mount(&server)
            .await;
        server
    }

    async fn client_of(server: &MockServer) -> Client {
        let kubeconfig: Kubeconfig = serde_json::from_value(json!({
            "apiVersion": "v1", "kind": "Config",
            "clusters": [{ "name": "kind-lab", "cluster": { "server": server.uri() } }],
            "contexts": [{ "name": "kind-lab", "context": { "cluster": "kind-lab", "user": "avery" } }],
            "users": [{ "name": "avery", "user": { "token": "a-person-s-token" } }],
            "current-context": "kind-lab",
        }))
        .expect("kubeconfig");
        let file = tempfile::NamedTempFile::new().expect("file");
        std::fs::write(file.path(), serde_json::to_vec(&kubeconfig).expect("json")).expect("write");
        client(Some(file.path()), "kind-lab")
            .await
            .expect("client")
            .0
    }

    /// The writes the API server received, in order, as `METHOD path`.
    async fn writes(server: &MockServer) -> Vec<String> {
        server
            .received_requests()
            .await
            .expect("recorded")
            .iter()
            .filter(|r| r.method.as_str() == "PATCH" || r.url.path() == DEFINITION)
            .map(|r| format!("{} {}", r.method, r.url.path()))
            .collect()
    }

    const NAMESPACE: &str = "PATCH /api/v1/namespaces/tenir-system";
    const ACCOUNT: &str = "PATCH /api/v1/namespaces/tenir-system/serviceaccounts/tenir-keeper";
    const PROJECT: &str =
        "PATCH /apis/argoproj.io/v1alpha1/namespaces/argocd/appprojects/tenir-system";
    const SECRET: &str = "PATCH /api/v1/namespaces/tenir-system/secrets/tenir-github-app";

    #[tokio::test]
    async fn namespaces_and_definitions_are_applied_before_the_rest() {
        let cluster = Cluster::new(0);
        let server = api_server(&cluster).await;
        let applied = apply(
            &client_of(&server).await,
            MANIFESTS,
            Duration::from_secs(10),
        )
        .await
        .expect("applied");
        let patched: Vec<String> = writes(&server)
            .await
            .into_iter()
            .filter(|w| w.starts_with("PATCH"))
            .collect();
        assert_eq!(
            patched,
            vec![
                NAMESPACE,
                &format!("PATCH {DEFINITION}"),
                SECRET,
                ACCOUNT,
                PROJECT,
            ]
        );
        assert_eq!(
            (
                applied.objects,
                applied.applied,
                applied.unchanged,
                applied.definitions
            ),
            (5, 5, 0, 1)
        );
    }

    #[tokio::test]
    async fn the_rest_waits_until_every_definition_is_established() {
        let cluster = Cluster::new(2);
        let server = api_server(&cluster).await;
        apply(
            &client_of(&server).await,
            MANIFESTS,
            Duration::from_secs(10),
        )
        .await
        .expect("applied");
        let seen = writes(&server).await;
        let definition = seen
            .iter()
            .position(|w| *w == format!("PATCH {DEFINITION}"))
            .expect("the definition is applied");
        let read = format!("GET {DEFINITION}");
        assert_eq!(
            seen[definition + 1..definition + 5],
            [read.as_str(), read.as_str(), read.as_str(), SECRET],
            "two reads that are not Established yet, the one that is, then the Secrets"
        );
    }

    #[tokio::test]
    async fn every_object_is_applied_server_side_as_tenir_forced_with_the_person_s_credentials() {
        let cluster = Cluster::new(0);
        let server = api_server(&cluster).await;
        apply(
            &client_of(&server).await,
            MANIFESTS,
            Duration::from_secs(10),
        )
        .await
        .expect("applied");
        let patches: Vec<Request> = server
            .received_requests()
            .await
            .expect("recorded")
            .into_iter()
            .filter(|r| r.method.as_str() == "PATCH")
            .collect();
        assert_eq!(patches.len(), 5);
        for request in patches {
            let query: BTreeMap<String, String> = request.url.query_pairs().into_owned().collect();
            assert_eq!(
                query.get("fieldManager").map(String::as_str),
                Some(FIELD_MANAGER)
            );
            assert_eq!(query.get("force").map(String::as_str), Some("true"));
            assert_eq!(
                request
                    .headers
                    .get("content-type")
                    .map(|v| v.to_str().unwrap_or_default()),
                Some("application/apply-patch+yaml"),
                "server-side apply"
            );
            assert_eq!(
                request
                    .headers
                    .get("authorization")
                    .map(|v| v.to_str().unwrap_or_default()),
                Some("Bearer a-person-s-token"),
                "with the person's own credentials"
            );
        }
    }

    #[tokio::test]
    async fn a_second_apply_changes_nothing_and_leaves_the_secret_as_it_is() {
        let cluster = Cluster::new(0);
        let server = api_server(&cluster).await;
        let client = client_of(&server).await;
        apply(&client, MANIFESTS, Duration::from_secs(10))
            .await
            .expect("the first apply");
        let before = writes(&server).await.len();
        let again = apply(&client, MANIFESTS, Duration::from_secs(10))
            .await
            .expect("the second apply");
        assert_eq!((again.applied, again.unchanged), (0, 4), "{again:?}");
        assert_eq!(again.kept, vec!["Secret tenir-system/tenir-github-app"]);
        let secret_writes = writes(&server).await[before..]
            .iter()
            .filter(|w| w.contains("/secrets/"))
            .count();
        assert_eq!(secret_writes, 0, "the Secret on the cluster is not written");
    }

    #[tokio::test]
    async fn real_secrets_in_place_of_the_placeholders_are_kept_by_a_later_apply() {
        let cluster = Cluster::new(0);
        let server = api_server(&cluster).await;
        let client = client_of(&server).await;
        let mut objects = objects(MANIFESTS).expect("the manifests");
        let placeholder = objects
            .iter_mut()
            .find(|o| o["kind"] == "Secret")
            .expect("a placeholder");
        placeholder["stringData"] = json!({ "app-id": "123456" });
        apply_objects(&client, objects, &[], Duration::from_secs(10))
            .await
            .expect("the first apply, with the real Secret");
        let written: Vec<Value> = server
            .received_requests()
            .await
            .expect("recorded")
            .iter()
            .filter(|r| {
                r.method.as_str() == "PATCH" && r.url.path().ends_with("/secrets/tenir-github-app")
            })
            .map(|r| serde_json::from_slice(&r.body).expect("json"))
            .collect();
        assert_eq!(written.len(), 1);
        assert_eq!(
            written[0]["stringData"]["app-id"], "123456",
            "the real value, not the placeholder"
        );
        let again = apply(&client, MANIFESTS, Duration::from_secs(10))
            .await
            .expect("the manifests again, placeholders and all");
        assert_eq!(again.kept, vec!["Secret tenir-system/tenir-github-app"]);
        let secret_writes = server
            .received_requests()
            .await
            .expect("recorded")
            .iter()
            .filter(|r| {
                r.method.as_str() == "PATCH" && r.url.path().ends_with("/secrets/tenir-github-app")
            })
            .count();
        assert_eq!(
            secret_writes, 1,
            "the placeholder never goes over the real Secret"
        );
    }

    #[tokio::test]
    async fn a_definition_never_established_stops_the_apply_before_the_rest() {
        let cluster = Cluster::new(usize::MAX);
        let server = api_server(&cluster).await;
        let error = apply(
            &client_of(&server).await,
            MANIFESTS,
            Duration::from_millis(600),
        )
        .await
        .expect_err("not established");
        assert!(
            error
                .to_string()
                .contains("appprojects.argoproj.io was not Established"),
            "{error:#}"
        );
        let patched: Vec<String> = writes(&server)
            .await
            .into_iter()
            .filter(|w| w.starts_with("PATCH"))
            .collect();
        assert_eq!(
            patched.len(),
            2,
            "only the namespace and the definition: {patched:?}"
        );
    }

    #[tokio::test]
    async fn a_kind_the_cluster_does_not_serve_is_named() {
        let cluster = Cluster::new(0);
        let server = api_server(&cluster).await;
        let manifests = "apiVersion: example.test/v1\nkind: Widget\nmetadata:\n  name: one\n  namespace: tenir-system\n";
        let error = apply(&client_of(&server).await, manifests, Duration::from_secs(1))
            .await
            .expect_err("not served");
        assert!(
            format!("{error:#}").contains("the cluster serves no Widget in example.test/v1"),
            "{error:#}"
        );
    }
}
