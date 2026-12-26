// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The step `install`: Tenir's bootstrap manifests, as `tenir install`
//! prints them, applied to the person's cluster through their own
//! kubeconfig's context, with the keeper's real credentials in place of the
//! placeholders, so that the keeper starts on them and nothing is restarted
//! by hand. The registry's Secrets are the person's: the keeper and Tenir's
//! service accounts name them, and Tenir writes none. Then it waits until the keeper is ready, and keeps where it
//! answers: its Service, which a later command reaches through a
//! port-forward of the person's own. [`remove`] deletes what `tenir install
//! --uninstall` lists, and nothing else.

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::core::v1::Secret;
use kube::Api;
use serde_json::{Value, json};

use super::record;
use super::state::App;
use crate::cmd::apply;
use crate::cmd::install::{self as bootstrap, Gitops, Install, Part};
use crate::cmd::login::{Keeper, KeeperService};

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
    /// Tenir's own image, pinned by its digest when it could be read.
    pub image: &'a str,
    /// The charter's `registry`, whose Secrets the keeper and Tenir's
    /// service accounts name; `None` on a cluster for models without one.
    pub registry: Option<tenir_record::charter::Registry>,
    /// Where the keeper and its Jobs reach the registry when not at its
    /// own name.
    pub registry_endpoint: Option<&'a tenir_oci::wrap::Endpoint>,
    pub say: &'a dyn Fn(&str),
}

/// Tenir's bootstrap manifests for the cluster, as `tenir install` prints
/// them, with where the keeper reaches the registry when one is given, and
/// the Secrets of the charter's registry.
fn manifests(
    cluster: &str,
    repository: String,
    image: &str,
    endpoint: Option<&tenir_oci::wrap::Endpoint>,
    registry: Option<&tenir_record::charter::Registry>,
) -> anyhow::Result<String> {
    bootstrap::manifests(&Install {
        cluster: cluster.to_owned(),
        record: Some(repository),
        gitops: Gitops::None,
        image: Some(image.to_owned()),
        registry_endpoint: endpoint.into_iter().cloned().collect(),
        registry_read: false,
        charter: None,
        registry: registry.cloned(),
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
        record_url(inputs.web, &inputs.record.repository),
        inputs.image,
        inputs.registry_endpoint,
        inputs.registry.as_ref(),
    )?;
    let objects = apply::objects(&manifests)?;
    let keeper = KeeperService {
        kubeconfig: inputs.kubeconfig.map(Path::to_owned),
        context: inputs.context.to_owned(),
        ..service(&objects)?
    };
    let objects = with_credentials(objects, inputs)?;
    let (client, server) = apply::client(inputs.kubeconfig, inputs.context).await?;
    (inputs.say)(&format!(
        "applying Tenir's bootstrap manifests to {server}, through the context {}",
        inputs.context
    ));
    let applied = apply::apply_objects(&client, objects, &[], apply::WAIT).await?;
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
        kubeconfig: None,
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

/// The record as Argo CD clones it, from GitHub's pages at `web`.
pub fn record_url(web: &str, repository: &str) -> String {
    format!("{}/{repository}.git", web.trim_end_matches('/'))
}

/// The Secret that Argo CD reads a record with, as `down` finds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    /// For this record: it goes with Tenir.
    Ours,
    /// For anything else: it stays.
    Another,
    Missing,
}

/// Whose the Secret is that Argo CD reads the record at `url` with. Its
/// address alone is looked at, and nothing it holds is ever said.
pub async fn key(client: &kube::Client, url: &str) -> anyhow::Result<Key> {
    let namespace = bootstrap::namespace(&crate::cmd::packs()?, "argo-cd");
    let found = Api::<Secret>::namespaced(client.clone(), &namespace)
        .get_opt(bootstrap::RECORD_SECRET)
        .await
        .with_context(|| {
            format!(
                "reading the Secret {namespace}/{}",
                bootstrap::RECORD_SECRET
            )
        })?;
    let Some(secret) = found else {
        return Ok(Key::Missing);
    };
    let address = secret.data.as_ref().and_then(|d| d.get("url"));
    let ours = address
        .and_then(|a| std::str::from_utf8(&a.0).ok())
        .is_some_and(|a| bootstrap::same_repository(a, url));
    Ok(if ours { Key::Ours } else { Key::Another })
}

/// Deletes what `tenir install --uninstall` lists, in its order, and gives
/// the parts that something of was there, and whose the record's Secret was.
/// What the record built stays, and so do the cluster and Argo CD, and that
/// Secret when it is not for the record at `url`. A deletion that fails says
/// what went before it.
pub async fn remove(client: &kube::Client, url: &str) -> anyhow::Result<(Vec<Part>, Key)> {
    let key = key(client, url).await.context("nothing was removed")?;
    let mut gone = Vec::new();
    let mut names: Vec<String> = Vec::new();
    for removal in bootstrap::removals()? {
        if removal.part == Part::Key && key != Key::Ours {
            continue;
        }
        let namespace = removal.namespace.as_deref();
        for (kind, plural) in removal.kinds {
            for name in &removal.names {
                let there =
                    apply::delete(client, removal.api_version, kind, plural, namespace, name)
                        .await
                        .with_context(|| {
                            if names.is_empty() {
                                "nothing was removed".to_owned()
                            } else {
                                format!(
                                    "Tenir is only partly removed: {} went. Once the cause is fixed, run tenir onboard down again",
                                    names.join(", ")
                                )
                            }
                        })?;
                if there {
                    names.push(match namespace {
                        Some(namespace) => format!("{kind} {namespace}/{name}"),
                        None => format!("{kind} {name}"),
                    });
                    if !gone.contains(&removal.part) {
                        gone.push(removal.part);
                    }
                }
            }
        }
    }
    Ok((gone, key))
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
    /// pods reach as tenir-any-registry: the keeper is told where. The
    /// keeper reads with the Secret the person named, and writes none.
    #[test]
    fn the_keeper_is_told_where_pods_reach_the_registry_and_its_secret() {
        let endpoint: tenir_oci::wrap::Endpoint = "localhost:5021=http://tenir-any-registry:5000"
            .parse()
            .expect("an endpoint");
        let repository = "https://github.com/acme/record.git".to_owned();
        let image = "localhost:5021/tenir/tenir@sha256:0000000000000000000000000000000000000000000000000000000000000000";
        let registry = crate::cmd::registry_secrets::registry(
            Some("localhost:5021/tenir"),
            None,
            Some("acme-registry-push"),
            Some("acme-registry-read"),
            Some("acme-registry-pull"),
        )
        .expect("names")
        .expect("a registry");
        let told = manifests(
            "onb",
            repository.clone(),
            image,
            Some(&endpoint),
            Some(&registry),
        )
        .expect("manifests");
        assert!(
            told.contains(
                "TENIR_REGISTRY_ENDPOINTS: localhost:5021=http://tenir-any-registry:5000"
            ),
            "{told}"
        );
        let untold = manifests("onb", repository, image, None, Some(&registry)).expect("manifests");
        assert!(!untold.contains("TENIR_REGISTRY_ENDPOINTS"), "{untold}");
        assert!(told.contains("TENIR_REGISTRY_READ: required"), "{told}");
        assert!(
            told.contains("TENIR_REGISTRY_READ_SECRET: acme-registry-read"),
            "{told}"
        );
        assert!(told.contains("secretName: acme-registry-read"), "{told}");
        assert!(told.contains("- name: acme-registry-pull"), "{told}");
        assert!(
            !told.contains("kind: Secret\ntype: kubernetes.io/dockerconfigjson"),
            "{told}"
        );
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
                kubeconfig: None,
                context: String::new(),
                namespace: "tenir-system".into(),
                service: "tenir-keeper".into(),
                port: 8080,
            }
        );
        assert!(service(&objects[..1]).is_err());
    }
}
