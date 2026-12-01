// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The step `install`: Tenir's bootstrap manifests, as `tenir install`
//! prints them, applied to the person's cluster through their own
//! kubeconfig's context, with the keeper's real credentials in place of the
//! placeholders, so that the keeper starts on them and nothing is restarted
//! by hand. Then it waits until the keeper is ready, and keeps where it
//! answers: its Service, which a later command reaches through a
//! port-forward of the person's own. `down` removes what `tenir install
//! --uninstall` lists, through the same context, and nothing else.

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};
use k8s_openapi::api::apps::v1::Deployment;
use kube::Api;
use serde_json::{Value, json};

use super::record;
use super::state::App;
use crate::cmd::apply;
use crate::cmd::install::{self as bootstrap, Gitops, Install};
use crate::cmd::login::{Keeper, KeeperService};
use crate::cmd::snapshot_keys;

/// The keeper's Deployment and Service, as `tenir install` names them.
const KEEPER: &str = "tenir-keeper";
/// How long the keeper has to be ready, as the quickstart waits for it.
const READY: Duration = Duration::from_secs(300);

pub struct Inputs<'a> {
    /// The cluster's name in the record.
    pub cluster: &'a str,
    /// The context of the person's kubeconfig, and the kubeconfig when it
    /// is not the one `kubectl` uses.
    pub context: &'a str,
    pub kubeconfig: Option<&'a Path>,
    /// GitHub's pages, where Argo CD clones the record from.
    pub web: &'a str,
    pub record: &'a record::Made,
    /// Tenir's app: the keeper signs in as it, and Argo CD reads the record
    /// with it.
    pub tenir: &'a App,
    /// The app whose check alone is the gate's.
    pub verify: &'a App,
    /// Tenir's own image in the cluster's registry, pinned by its digest.
    pub image: &'a str,
    /// The registry's credentials, as Docker configurations for it alone.
    pub registry: Registry,
    /// Where the keeper and its Jobs reach the registry when not at its
    /// own name.
    pub registry_endpoint: Option<&'a tenir_oci::wrap::Endpoint>,
    /// The snapshot bucket's keys, written to the Secret the object-store
    /// sidecars read.
    pub snapshot_keys: Option<&'a snapshot_keys::Keys>,
    pub say: &'a dyn Fn(&str),
}

/// The registry's credentials the cluster gets, each a Docker
/// configuration of the registry alone, written from the person's files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registry {
    /// What the keeper's Jobs push with, in `tenir-registry-push`: empty
    /// `auths` without a push file.
    pub push: String,
    /// What the keeper reads the registry with, in `tenir-registry-read`:
    /// the read file's, or else the push file's.
    pub read: Option<String>,
    /// Whether the read credentials also go to the pull secret
    /// `tenir-registry-pull`, on every service account of Tenir's
    /// namespaces, for kubelet's pulls.
    pub pull_secret: bool,
}

/// Tenir's bootstrap manifests for the cluster, as `tenir install` prints
/// them, with where the keeper reaches the registry when one is given.
fn manifests(
    cluster: &str,
    repository: String,
    image: &str,
    endpoint: Option<&tenir_oci::wrap::Endpoint>,
) -> anyhow::Result<String> {
    bootstrap::manifests(&Install {
        cluster: cluster.to_owned(),
        repository: Some(repository),
        gitops: Gitops::None,
        image: Some(image.to_owned()),
        registry_endpoint: endpoint.into_iter().cloned().collect(),
        uninstall: false,
        apply: false,
        context: None,
        kubeconfig: None,
    })
}

/// Installs Tenir, waits for the keeper, and gives the step's note and
/// where the keeper answers.
pub async fn make(inputs: &Inputs<'_>) -> anyhow::Result<(String, Keeper)> {
    let manifests = manifests(
        inputs.cluster,
        format!(
            "{}/{}.git",
            inputs.web.trim_end_matches('/'),
            inputs.record.repository
        ),
        inputs.image,
        inputs.registry_endpoint,
    )?;
    let objects = apply::objects(&manifests)?;
    let keeper = KeeperService {
        context: inputs.context.to_owned(),
        ..service(&objects)?
    };
    let objects = with_credentials(objects, inputs)?;
    let (objects, secrets) = with_registry(objects, &inputs.registry);
    let (client, server) = apply::client(inputs.kubeconfig, inputs.context).await?;
    (inputs.say)(&format!(
        "applying Tenir's bootstrap manifests to {server}, through the context {}",
        inputs.context
    ));
    let applied = apply::apply_objects(&client, objects, apply::WAIT).await?;
    // The registry's credentials replace what a run before wrote: the
    // person may have given other files since.
    put_secrets(&client, &secrets).await?;
    // The bucket's keys replace what a run before wrote, as the registry's do.
    if let Some(keys) = inputs.snapshot_keys {
        let namespace = crate::cmd::install::namespace(&crate::cmd::packs()?, "agent-substrate");
        (inputs.say)(&snapshot_keys::write(&client, &namespace, keys).await?);
    }
    (inputs.say)("waiting for the keeper to be ready");
    ready(&client, &keeper, READY).await?;
    let note = format!(
        "{} objects: {} applied, {} as they were, {} Secret(s) left as the cluster had them; the keeper is ready, at {}",
        applied.objects,
        applied.applied,
        applied.unchanged,
        applied.kept.len(),
        Keeper::Service(keeper.clone())
    );
    Ok((note, Keeper::Service(keeper)))
}

/// The keeper's Service among the manifests, as a command reaches it from
/// the person's shell.
fn service(objects: &[Value]) -> anyhow::Result<KeeperService> {
    let found = objects
        .iter()
        .find(|o| o["kind"] == "Service" && o["metadata"]["name"] == KEEPER)
        .context("Tenir's bootstrap manifests have no Service tenir-keeper")?;
    let namespace = found["metadata"]["namespace"]
        .as_str()
        .context("the Service tenir-keeper names no namespace")?;
    let port = found["spec"]["ports"][0]["port"]
        .as_u64()
        .and_then(|p| u16::try_from(p).ok())
        .context("the Service tenir-keeper has no port")?;
    Ok(KeeperService {
        context: String::new(),
        namespace: namespace.to_owned(),
        service: KEEPER.to_owned(),
        port,
    })
}

/// The objects with the keeper's and Argo CD's real credentials in place of
/// the placeholders.
fn with_credentials(objects: Vec<Value>, inputs: &Inputs<'_>) -> anyhow::Result<Vec<Value>> {
    let tenir = inputs.tenir;
    let Some(installation) = tenir.installation_id else {
        bail!("{} is not installed on the record yet", tenir.slug);
    };
    let key = std::fs::read_to_string(&tenir.key_file)
        .with_context(|| format!("reading {}'s key, {}", tenir.slug, tenir.key_file.display()))?;
    super::shown::hold_key(&key);
    let (app, installation) = (tenir.id.to_string(), installation.to_string());
    let mut with = Vec::with_capacity(objects.len() + 1);
    let (mut keeper, mut argo_cd) = (false, false);
    for mut object in objects {
        let secret = object["kind"] == "Secret";
        match object["metadata"]["name"].as_str() {
            Some("tenir-github-app") if secret => {
                object["stringData"] = json!({
                    "app-id": app,
                    "installation-id": installation,
                    "private-key.pem": key,
                    "verify-app-id": inputs.verify.id.to_string(),
                });
                with.push(object);
                keeper = true;
            }
            Some("tenir-record-repository") if secret => {
                let data = &mut object["stringData"];
                data["githubAppID"] = json!(app);
                data["githubAppInstallationID"] = json!(installation);
                data["githubAppPrivateKey"] = json!(key);
                with.push(object);
                argo_cd = true;
            }
            _ => with.push(object),
        }
    }
    if !(keeper && argo_cd) {
        bail!(
            "Tenir's bootstrap manifests have no placeholder for the keeper's or Argo CD's credentials"
        );
    }
    Ok(with)
}

/// A `kubernetes.io/dockerconfigjson` Secret of the registry's.
fn registry_secret(name: &str, namespace: &str, config: &str) -> Value {
    json!({
        "apiVersion": "v1",
        "kind": "Secret",
        "metadata": {
            "name": name,
            "namespace": namespace,
            "labels": { "app.kubernetes.io/managed-by": "tenir" },
        },
        "type": "kubernetes.io/dockerconfigjson",
        "stringData": { ".dockerconfigjson": config },
    })
}

/// The registry's Secrets for the keeper's namespace, and, with a pull
/// secret, one in each namespace of the manifests, named on each of their
/// service accounts and on their `default` one, for kubelet's pulls.
fn with_registry(mut objects: Vec<Value>, registry: &Registry) -> (Vec<Value>, Vec<Value>) {
    let keeper_namespace = objects
        .iter()
        .find(|o| o["kind"] == "Secret" && o["metadata"]["name"] == "tenir-github-app")
        .and_then(|o| o["metadata"]["namespace"].as_str())
        .unwrap_or("tenir-system")
        .to_owned();
    let mut secrets = vec![registry_secret(
        super::credentials::PUSH_SECRET,
        &keeper_namespace,
        &registry.push,
    )];
    let Some(read) = &registry.read else {
        return (objects, secrets);
    };
    secrets.push(registry_secret(
        super::credentials::READ_SECRET,
        &keeper_namespace,
        read,
    ));
    if !registry.pull_secret {
        return (objects, secrets);
    }
    let namespaces: Vec<String> = objects
        .iter()
        .filter(|o| o["kind"] == "Namespace")
        .filter_map(|o| o["metadata"]["name"].as_str().map(str::to_owned))
        .collect();
    let pull = json!([{ "name": super::credentials::PULL_SECRET }]);
    for object in &mut objects {
        if object["kind"] == "ServiceAccount" {
            object["imagePullSecrets"] = pull.clone();
        }
    }
    for namespace in &namespaces {
        secrets.push(registry_secret(
            super::credentials::PULL_SECRET,
            namespace,
            read,
        ));
        objects.push(json!({
            "apiVersion": "v1",
            "kind": "ServiceAccount",
            "metadata": { "name": "default", "namespace": namespace },
            "imagePullSecrets": pull,
        }));
    }
    (objects, secrets)
}

/// Each Secret applied as Tenir's, in place of what the cluster had.
async fn put_secrets(client: &kube::Client, secrets: &[Value]) -> anyhow::Result<()> {
    use k8s_openapi::api::core::v1::Secret;
    use kube::api::{Patch, PatchParams};
    for secret in secrets {
        let name = secret["metadata"]["name"].as_str().unwrap_or_default();
        let namespace = secret["metadata"]["namespace"].as_str().unwrap_or_default();
        let api: Api<Secret> = Api::namespaced(client.clone(), namespace);
        api.patch(
            name,
            &PatchParams::apply(apply::FIELD_MANAGER).force(),
            &Patch::Apply(secret),
        )
        .await
        .with_context(|| format!("writing the Secret {namespace}/{name}"))?;
    }
    Ok(())
}

/// What `tenir install --uninstall` lists, deleted through the context, in
/// its order: Argo CD's applications and projects of the record, then the
/// keeper's namespace and its cluster-wide reader. What the record built
/// stays, and so do the cluster and Argo CD. The objects deleted, by name.
pub async fn remove(
    kubeconfig: Option<&Path>,
    context: &str,
    say: &dyn Fn(&str),
) -> anyhow::Result<Vec<String>> {
    let packs = crate::cmd::packs()?;
    let argo = bootstrap::namespace(&packs, "argo-cd");
    let tenir = bootstrap::namespace(&packs, "tenir");
    let (client, server) = apply::client(kubeconfig, context).await?;
    say(&format!(
        "removing what Tenir installed from {server}, through the context {context}"
    ));
    let argo_cd = "argoproj.io/v1alpha1";
    let rbac = "rbac.authorization.k8s.io/v1";
    let objects: [(&str, &str, &str, Option<&str>, &str); 7] = [
        (
            argo_cd,
            "Application",
            "applications",
            Some(&argo),
            "tenir-system",
        ),
        (
            argo_cd,
            "Application",
            "applications",
            Some(&argo),
            "tenir-apps",
        ),
        (
            argo_cd,
            "AppProject",
            "appprojects",
            Some(&argo),
            "tenir-system",
        ),
        (
            argo_cd,
            "AppProject",
            "appprojects",
            Some(&argo),
            "tenir-apps",
        ),
        ("v1", "Namespace", "namespaces", None, &tenir),
        (
            rbac,
            "ClusterRoleBinding",
            "clusterrolebindings",
            None,
            "tenir-reader",
        ),
        (rbac, "ClusterRole", "clusterroles", None, "tenir-reader"),
    ];
    let mut gone = Vec::new();
    for (api_version, kind, plural, namespace, name) in objects {
        if apply::delete(&client, api_version, kind, plural, namespace, name).await? {
            gone.push(match namespace {
                Some(namespace) => format!("{kind} {namespace}/{name}"),
                None => format!("{kind} {name}"),
            });
        }
    }
    Ok(gone)
}

/// Whether the keeper's Deployment runs its latest version, ready.
fn available(deployment: &Deployment) -> bool {
    let generation = deployment.metadata.generation.unwrap_or_default();
    deployment.status.as_ref().is_some_and(|s| {
        s.observed_generation.unwrap_or_default() >= generation
            && s.updated_replicas.unwrap_or_default() >= 1
            && s.available_replicas.unwrap_or_default() >= 1
    })
}

/// Waits up to `wait` for the keeper's Deployment to be available.
async fn ready(
    client: &kube::Client,
    keeper: &KeeperService,
    wait: Duration,
) -> anyhow::Result<()> {
    let deployments: Api<Deployment> = Api::namespaced(client.clone(), &keeper.namespace);
    let started = Instant::now();
    loop {
        let found = deployments
            .get_opt(KEEPER)
            .await
            .with_context(|| format!("reading the Deployment {}/{KEEPER}", keeper.namespace))?;
        if found.as_ref().is_some_and(available) {
            return Ok(());
        }
        if started.elapsed() >= wait {
            bail!(
                "the keeper was not ready after {} s: kubectl -n {} describe deployment/{KEEPER} says why",
                wait.as_secs(),
                keeper.namespace
            );
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

#[cfg(test)]
mod tests {
    use k8s_openapi::api::apps::v1::DeploymentStatus;

    use super::*;

    fn deployment(generation: i64, observed: i64, updated: i32, available: i32) -> Deployment {
        let mut d = Deployment::default();
        d.metadata.generation = Some(generation);
        d.status = Some(DeploymentStatus {
            observed_generation: Some(observed),
            updated_replicas: Some(updated),
            available_replicas: Some(available),
            ..DeploymentStatus::default()
        });
        d
    }

    #[test]
    fn the_keeper_is_ready_once_its_latest_version_is_available() {
        assert!(available(&deployment(2, 2, 1, 1)));
        assert!(!available(&deployment(2, 1, 1, 1)), "an older version");
        assert!(!available(&deployment(2, 2, 0, 1)), "not updated yet");
        assert!(!available(&deployment(2, 2, 1, 0)), "not available yet");
        assert!(!available(&Deployment::default()), "no status yet");
    }

    /// The stand-in registry the machine pushes to at localhost:5021, which
    /// pods reach as tenir-any-registry: the keeper is told where.
    #[test]
    fn the_keeper_is_told_where_pods_reach_the_registry() {
        let endpoint: tenir_oci::wrap::Endpoint = "localhost:5021=http://tenir-any-registry:5000"
            .parse()
            .expect("an endpoint");
        let repository = "https://github.com/acme/record.git".to_owned();
        let image = "localhost:5021/tenir/tenir@sha256:0000000000000000000000000000000000000000000000000000000000000000";
        let told = manifests("onb", repository.clone(), image, Some(&endpoint)).expect("manifests");
        assert!(
            told.contains(
                "TENIR_REGISTRY_ENDPOINTS: localhost:5021=http://tenir-any-registry:5000"
            ),
            "{told}"
        );
        let untold = manifests("onb", repository, image, None).expect("manifests");
        assert!(!untold.contains("TENIR_REGISTRY_ENDPOINTS"), "{untold}");
    }

    #[test]
    fn the_keeper_s_service_is_the_manifests_own() {
        let objects = vec![
            json!({ "kind": "Service", "metadata": { "name": "argocd-server", "namespace": "argocd" }, "spec": { "ports": [{ "port": 80 }] } }),
            json!({ "kind": "Service", "metadata": { "name": "tenir-keeper", "namespace": "tenir-system" }, "spec": { "ports": [{ "port": 8080 }] } }),
        ];
        assert_eq!(
            service(&objects).expect("found"),
            KeeperService {
                context: String::new(),
                namespace: "tenir-system".into(),
                service: "tenir-keeper".into(),
                port: 8080,
            }
        );
        assert!(service(&objects[..1]).is_err());
    }
}
