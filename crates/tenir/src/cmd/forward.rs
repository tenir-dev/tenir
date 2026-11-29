// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A port-forward to a Service, through the person's own kubeconfig, as
//! `kubectl port-forward service/<name>` makes one: for the commands that
//! reach the keeper from a shell of the person's, such as `tenir status`, to
//! open for as long as they run. It listens on 127.0.0.1 at a port the
//! system chooses, and carries each connection to a ready pod behind the
//! Service through the API server. Dropping it closes it.
//!
//! It is the person's right, through their credentials, as `kubectl
//! port-forward` is: their kubeconfig must let them read the Service and its
//! pods and create `pods/portforward` in its namespace.

// tenir status, run and runs call it once the context names the keeper's
// Service; until then only the tests do.
#![cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the readers of the keeper call it in a change of their own"
    )
)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use anyhow::Context;
use k8s_openapi::api::core::v1::{Pod, Service, ServicePort};
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use kube::Client;
use kube::api::{Api, ListParams};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;

/// An open port-forward. Dropping it stops it, and the connections it
/// carries.
#[derive(Debug)]
pub struct Forward {
    address: String,
    target: String,
    error: Arc<Mutex<Option<String>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Forward {
    /// Where the Service is reached: `http://127.0.0.1:<port>`.
    pub fn address(&self) -> &str {
        &self.address
    }

    /// Where the connections go: `<namespace>/<pod>:<port>`.
    pub fn target(&self) -> &str {
        &self.target
    }

    /// Why the last connection that failed did, such as a kubeconfig that may
    /// not create `pods/portforward`, for a caller whose request was cut.
    pub fn last_error(&self) -> Option<String> {
        self.error.lock().ok().and_then(|e| e.clone())
    }
}

impl Drop for Forward {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Opens a port-forward to `port` of the Service `namespace/service`, through
/// the context `context` of the person's kubeconfig, `$KUBECONFIG` or
/// `~/.kube/config` as kubectl reads them.
pub async fn open(
    context: &str,
    namespace: &str,
    service: &str,
    port: u16,
) -> anyhow::Result<Forward> {
    let (client, _) = super::apply::client(None, context).await?;
    open_with(client, namespace, service, port).await
}

/// As [`open`], with the caller's client.
pub async fn open_with(
    client: Client,
    namespace: &str,
    service: &str,
    port: u16,
) -> anyhow::Result<Forward> {
    let named = format!("the Service {namespace}/{service}");
    let found = Api::<Service>::namespaced(client.clone(), namespace)
        .get_opt(service)
        .await
        .with_context(|| format!("reading {named}"))?
        .with_context(|| format!("the cluster has no Service {namespace}/{service}"))?;
    let spec = found.spec.unwrap_or_default();
    let selector = spec
        .selector
        .filter(|s| !s.is_empty())
        .with_context(|| format!("{named} selects no pods"))?;
    let service_port = spec
        .ports
        .unwrap_or_default()
        .into_iter()
        .find(|p| p.port == i32::from(port))
        .with_context(|| format!("{named} has no port {port}"))?;
    let pods: Api<Pod> = Api::namespaced(client, namespace);
    let listed = pods
        .list(&ListParams::default().labels(&label_selector(&selector)))
        .await
        .with_context(|| format!("listing the pods of {named}"))?;
    let pod = ready(&listed.items).with_context(|| format!("no pod of {named} is ready"))?;
    let target_port = container_port(&service_port, pod).with_context(|| named.clone())?;
    let name = pod.metadata.name.clone().unwrap_or_default();
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .context("listening on 127.0.0.1")?;
    let local = listener.local_addr().context("the local port")?.port();
    let error = Arc::new(Mutex::new(None));
    let task = tokio::spawn(serve(
        listener,
        pods,
        name.clone(),
        target_port,
        Arc::clone(&error),
    ));
    Ok(Forward {
        address: format!("http://127.0.0.1:{local}"),
        target: format!("{namespace}/{name}:{target_port}"),
        error,
        task,
    })
}

/// `key=value` pairs separated by commas, as a list's label selector.
fn label_selector(selector: &BTreeMap<String, String>) -> String {
    selector
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// The first pod by name that runs, is ready, and is not being deleted.
fn ready(pods: &[Pod]) -> Option<&Pod> {
    let mut candidates: Vec<&Pod> = pods
        .iter()
        .filter(|pod| pod.metadata.deletion_timestamp.is_none())
        .filter(|pod| {
            let status = pod.status.as_ref();
            status.and_then(|s| s.phase.as_deref()) == Some("Running")
                && status
                    .and_then(|s| s.conditions.as_ref())
                    .is_some_and(|c| c.iter().any(|c| c.type_ == "Ready" && c.status == "True"))
        })
        .collect();
    candidates.sort_by(|a, b| a.metadata.name.cmp(&b.metadata.name));
    candidates.first().copied()
}

/// The pod's port that the Service's port sends to: its `targetPort` as a
/// number, or the container port that has its name, or the port itself.
fn container_port(service_port: &ServicePort, pod: &Pod) -> anyhow::Result<u16> {
    let number = match &service_port.target_port {
        None => service_port.port,
        Some(IntOrString::Int(number)) => *number,
        Some(IntOrString::String(name)) => pod
            .spec
            .iter()
            .flat_map(|spec| &spec.containers)
            .flat_map(|container| container.ports.iter().flatten())
            .find(|p| p.name.as_deref() == Some(name.as_str()))
            .map(|p| p.container_port)
            .with_context(|| {
                format!(
                    "its port {} sends to a port named {name}, and the pod {} has none",
                    service_port.port,
                    pod.metadata.name.as_deref().unwrap_or("?")
                )
            })?,
    };
    u16::try_from(number).with_context(|| format!("{number} is not a port"))
}

/// Carries each connection on `listener` to `port` of `pod`.
async fn serve(
    listener: TcpListener,
    pods: Api<Pod>,
    pod: String,
    port: u16,
    error: Arc<Mutex<Option<String>>>,
) {
    // Dropped, as when the forward is, it stops the connections it holds.
    let mut connections = JoinSet::new();
    while let Ok((socket, _)) = listener.accept().await {
        while connections.try_join_next().is_some() {}
        let (pods, pod, error) = (pods.clone(), pod.clone(), Arc::clone(&error));
        connections.spawn(async move {
            if let Err(why) = carry(socket, &pods, &pod, port).await
                && let Ok(mut last) = error.lock()
            {
                *last = Some(format!("{why:#}"));
            }
        });
    }
}

async fn carry(mut socket: TcpStream, pods: &Api<Pod>, pod: &str, port: u16) -> anyhow::Result<()> {
    let mut forwarder = pods
        .portforward(pod, &[port])
        .await
        .with_context(|| format!("forwarding to the pod {pod}, port {port}"))?;
    let mut upstream = forwarder
        .take_stream(port)
        .context("the forward gave no stream")?;
    tokio::io::copy_bidirectional(&mut socket, &mut upstream)
        .await
        .context("carrying the connection")?;
    drop(upstream);
    forwarder.join().await.context("closing the forward")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    fn pod(name: &str, phase: &str, ready: &str, deleting: bool) -> Pod {
        let mut metadata = json!({ "name": name, "namespace": "tenir-system" });
        if deleting {
            metadata["deletionTimestamp"] = json!("2026-11-29T00:00:00Z");
        }
        serde_json::from_value(json!({
            "apiVersion": "v1", "kind": "Pod", "metadata": metadata,
            "spec": { "containers": [{ "name": "keeper", "image": "x",
                "ports": [{ "name": "http", "containerPort": 8080 }, { "name": "agent", "containerPort": 8081 }] }] },
            "status": { "phase": phase, "conditions": [{ "type": "Ready", "status": ready }] },
        }))
        .expect("a pod")
    }

    fn port(port: i32, target: Option<IntOrString>) -> ServicePort {
        ServicePort {
            port,
            target_port: target,
            ..ServicePort::default()
        }
    }

    #[test]
    fn a_selector_is_its_labels_in_order() {
        let selector = BTreeMap::from([
            (
                "app.kubernetes.io/name".to_owned(),
                "tenir-keeper".to_owned(),
            ),
            ("app".to_owned(), "keeper".to_owned()),
        ]);
        assert_eq!(
            label_selector(&selector),
            "app=keeper,app.kubernetes.io/name=tenir-keeper"
        );
    }

    #[test]
    fn the_first_ready_pod_is_taken() {
        let pods = [
            pod("keeper-c", "Running", "True", false),
            pod("keeper-a", "Running", "False", false),
            pod("keeper-b", "Running", "True", true),
            pod("keeper-d", "Pending", "True", false),
            pod("keeper-e", "Running", "True", false),
        ];
        assert_eq!(
            ready(&pods).and_then(|p| p.metadata.name.as_deref()),
            Some("keeper-c"),
            "not the unready, the deleting nor the pending one; the first by name of the rest"
        );
        assert!(ready(&pods[1..2]).is_none());
    }

    #[test]
    fn a_target_port_is_a_number_a_name_or_the_port_itself() {
        let keeper = pod("keeper", "Running", "True", false);
        assert_eq!(
            container_port(&port(80, Some(IntOrString::Int(8080))), &keeper).unwrap(),
            8080
        );
        assert_eq!(
            container_port(
                &port(80, Some(IntOrString::String("agent".into()))),
                &keeper
            )
            .unwrap(),
            8081
        );
        assert_eq!(container_port(&port(8080, None), &keeper).unwrap(), 8080);
        let error = container_port(&port(80, Some(IntOrString::String("grpc".into()))), &keeper)
            .expect_err("no such port");
        assert!(error.to_string().contains("named grpc"), "{error}");
    }

    async fn api_server() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(
                "/api/v1/namespaces/tenir-system/services/tenir-keeper",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "apiVersion": "v1", "kind": "Service",
                "metadata": { "name": "tenir-keeper", "namespace": "tenir-system" },
                "spec": { "selector": { "app": "tenir-keeper" },
                          "ports": [{ "port": 8080, "targetPort": "http" }] },
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/namespaces/tenir-system/pods"))
            .and(query_param("labelSelector", "app=tenir-keeper"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "apiVersion": "v1", "kind": "PodList", "metadata": {},
                "items": [pod("tenir-keeper-old", "Running", "False", false),
                          pod("tenir-keeper-new", "Running", "True", false)],
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({
                "kind": "Status", "apiVersion": "v1", "metadata": {},
                "status": "Failure", "reason": "NotFound", "code": 404, "message": "not found",
            })))
            .mount(&server)
            .await;
        server
    }

    fn client_of(server: &MockServer) -> Client {
        tenir_cluster::tls();
        let config = kube::Config::new(server.uri().parse().expect("a URL"));
        Client::try_from(config).expect("a client")
    }

    #[tokio::test]
    async fn it_listens_on_the_loopback_and_aims_at_the_ready_pod_s_named_port() {
        let server = api_server().await;
        let forward = open_with(client_of(&server), "tenir-system", "tenir-keeper", 8080)
            .await
            .expect("a forward");
        assert_eq!(forward.target(), "tenir-system/tenir-keeper-new:8080");
        let address = forward
            .address()
            .strip_prefix("http://127.0.0.1:")
            .expect("on the loopback");
        let port: u16 = address.parse().expect("a port");
        assert!(port > 0);
        assert!(
            TcpStream::connect(("127.0.0.1", port)).await.is_ok(),
            "it listens"
        );
        drop(forward);
        tokio::task::yield_now().await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(
            TcpStream::connect(("127.0.0.1", port)).await.is_err(),
            "dropping it closes it"
        );
    }

    #[tokio::test]
    async fn a_service_or_port_that_is_not_there_is_named() {
        let server = api_server().await;
        let client = client_of(&server);
        let error = open_with(client.clone(), "tenir-system", "tenir-console", 8080)
            .await
            .expect_err("no such Service");
        assert!(
            format!("{error:#}").contains("the cluster has no Service tenir-system/tenir-console"),
            "{error:#}"
        );
        let error = open_with(client, "tenir-system", "tenir-keeper", 9090)
            .await
            .expect_err("no such port");
        assert!(
            format!("{error:#}").contains("has no port 9090"),
            "{error:#}"
        );
    }

    /// Through a real cluster: `TENIR_TEST_FORWARD` names a context, a
    /// namespace, a Service and its port, as `kind-lab/argocd/argocd-server:80`,
    /// and an HTTP request through the forward is answered. Ignored unless
    /// asked for.
    #[tokio::test]
    #[ignore = "needs a cluster: TENIR_TEST_FORWARD"]
    async fn a_request_through_the_forward_is_answered() {
        let given = std::env::var("TENIR_TEST_FORWARD")
            .expect("TENIR_TEST_FORWARD names <context>/<namespace>/<service>:<port>");
        let (context, rest) = given.split_once('/').expect("a context");
        let (namespace, rest) = rest.split_once('/').expect("a namespace");
        let (service, port) = rest.split_once(':').expect("a port");
        let forward = open(context, namespace, service, port.parse().expect("a port"))
            .await
            .expect("a forward");
        // The Service's own answer, not where it sends to: Argo CD's server,
        // for one, answers plain HTTP with a redirect to HTTPS.
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("a client");
        let response = match client.get(forward.address()).send().await {
            Ok(response) => response,
            Err(e) => {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                panic!("{e:#}; {:?}", forward.last_error())
            }
        };
        assert!(response.status().as_u16() > 0, "{}", response.status());
        eprintln!(
            "{} through {}: {}",
            forward.address(),
            forward.target(),
            response.status()
        );
    }
}
