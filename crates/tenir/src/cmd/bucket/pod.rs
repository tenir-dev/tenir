// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The bucket asked from inside the cluster. Tenir's own image, from the
//! charter's registry, runs `tenir check-bucket` once, in a short-lived pod
//! in [`NAMESPACE`]. The keys are in a Secret of the check's own, which the
//! pod reads as its environment; its command line holds the endpoint, the
//! bucket and the region alone. The pod writes its answer to its
//! termination message, which preflight reads from the pod's status, so the
//! check needs no logs. The pod and its Secrets are removed after, whatever
//! the answer. Those that a check cut short leaves are removed by the next
//! check, once they are older than twice [`LIMIT`], so that a check running
//! at the same time keeps its own.

use std::path::Path;
use std::time::Duration;

use anyhow::Context as _;
use k8s_openapi::ByteString;
use k8s_openapi::api::core::v1::{Pod, Secret};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kube::api::{Api, DeleteParams, ListParams, PostParams};
use kube::config::{KubeConfigOptions, Kubeconfig};
use kube::{Client, Config};
use serde_json::json;

use super::{Answer, Bucket, FromCluster};
use crate::cmd::snapshot_keys::Keys;

/// The namespace the pod runs in, which every cluster has.
pub const NAMESPACE: &str = "default";
/// The pod's and its Secrets' `app.kubernetes.io/name`, and the start of
/// their names.
pub const NAME: &str = "tenir-bucket-check";
/// How long the pod has to end, from its creation. The cluster stops it
/// then too, with `activeDeadlineSeconds`.
pub const LIMIT: Duration = Duration::from_secs(120);
/// How often the pod is read while it runs.
const EVERY: Duration = Duration::from_secs(1);
/// The pod's one container.
const CONTAINER: &str = "check";
/// Where the pod writes its answer: the container's termination message.
const ANSWER_FILE: &str = "/dev/termination-log";
/// The user Tenir's image runs as.
const USER: i64 = 10001;
/// The exit status of a command line that does not parse: an image of
/// Tenir older than `tenir check-bucket`.
const USAGE: i32 = 64;
/// A container waiting for one of these does not start without a change.
const STUCK: [&str; 7] = [
    "ErrImagePull",
    "ImagePullBackOff",
    "InvalidImageName",
    "ErrImageNeverPull",
    "CreateContainerConfigError",
    "CreateContainerError",
    "RunContainerError",
];

/// What the check from the cluster runs with.
pub struct InCluster {
    /// A client of the person's context, which may create and delete pods
    /// and Secrets in [`NAMESPACE`].
    pub client: Client,
    /// Tenir's own image in the charter's registry.
    pub image: String,
    /// The registry's read credentials, as a `kubernetes.io/dockerconfigjson`
    /// Secret holds them, for the pod's pull; `None` when the nodes pull on
    /// their own.
    pub pull: Option<String>,
}

/// A client of the context named, or of the current one, of the
/// kubeconfig at `kubeconfig` or of the one `kubectl` would use. Unlike
/// preflight's reader, it may write.
pub async fn client(kubeconfig: Option<&Path>, context: Option<&str>) -> anyhow::Result<Client> {
    tenir_cluster::tls();
    let options = KubeConfigOptions {
        context: context.map(str::to_owned),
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
    .context("reading the kubeconfig's context")?;
    Client::try_from(config).context("a client for the cluster")
}

/// Asks the bucket from a pod in the cluster, and removes the pod and its
/// Secrets after. What could not be removed is said on standard error.
pub(super) async fn ask(cluster: &InCluster, bucket: &Bucket, keys: &Keys) -> FromCluster {
    let (from, left) = run(cluster, bucket, keys, LIMIT, EVERY).await;
    if let Some(left) = left {
        eprintln!("tenir: {left}");
    }
    from
}

/// The objects a check made, by name.
#[derive(Debug, Default)]
struct Made {
    secrets: Vec<String>,
    pod: Option<String>,
}

async fn run(
    cluster: &InCluster,
    bucket: &Bucket,
    keys: &Keys,
    limit: Duration,
    every: Duration,
) -> (FromCluster, Option<String>) {
    let pods: Api<Pod> = Api::namespaced(cluster.client.clone(), NAMESPACE);
    let secrets: Api<Secret> = Api::namespaced(cluster.client.clone(), NAMESPACE);
    sweep(&pods, &secrets, limit * 2).await;
    let mut made = Made::default();
    let from = match make_and_wait(
        &pods, &secrets, cluster, bucket, keys, limit, every, &mut made,
    )
    .await
    {
        Ok(answer) => FromCluster::Asked { answer },
        Err(reason) => FromCluster::Failed { reason },
    };
    let left = remove(&pods, &secrets, &made).await;
    (from, left)
}

#[allow(clippy::too_many_arguments)]
async fn make_and_wait(
    pods: &Api<Pod>,
    secrets: &Api<Secret>,
    cluster: &InCluster,
    bucket: &Bucket,
    keys: &Keys,
    limit: Duration,
    every: Duration,
    made: &mut Made,
) -> Result<Answer, String> {
    let create = PostParams::default();
    let keys_secret = secrets
        .create(&create, &keys_secret(keys))
        .await
        .map_err(|e| {
            format!(
                "the cluster refused its Secret in {NAMESPACE}: {}",
                said(&e)
            )
        })?;
    let keys_name = keys_secret.metadata.name.unwrap_or_default();
    made.secrets.push(keys_name.clone());
    let pull_name = match &cluster.pull {
        Some(config) => {
            let pull = secrets
                .create(&create, &pull_secret(config))
                .await
                .map_err(|e| {
                    format!(
                        "the cluster refused its pull Secret in {NAMESPACE}: {}",
                        said(&e)
                    )
                })?;
            let name = pull.metadata.name.unwrap_or_default();
            made.secrets.push(name.clone());
            Some(name)
        }
        None => None,
    };
    let created = pods
        .create(
            &create,
            &pod(&cluster.image, bucket, &keys_name, pull_name.as_deref()),
        )
        .await
        .map_err(|e| format!("the cluster refused its pod in {NAMESPACE}: {}", said(&e)))?;
    let name = created.metadata.name.unwrap_or_default();
    made.pod = Some(name.clone());
    let started = tokio::time::Instant::now();
    loop {
        let seen = pods
            .get(&name)
            .await
            .map_err(|e| format!("reading its pod {NAMESPACE}/{name}: {}", said(&e)))?;
        if let Some(ended) = ended(&seen, &cluster.image) {
            return ended;
        }
        if started.elapsed() >= limit {
            return Err(format!(
                "its pod {NAMESPACE}/{name} did not end within {} s{}",
                limit.as_secs(),
                waiting_on(&seen)
            ));
        }
        tokio::time::sleep(every).await;
    }
}

/// The answer, or why there is none, once the pod has ended or cannot start.
fn ended(pod: &Pod, image: &str) -> Option<Result<Answer, String>> {
    let status = pod.status.as_ref()?;
    let state = status
        .container_statuses
        .iter()
        .flatten()
        .find(|c| c.name == CONTAINER)
        .and_then(|c| c.state.as_ref());
    if let Some(terminated) = state.and_then(|s| s.terminated.as_ref()) {
        let message = terminated.message.as_deref().unwrap_or_default().trim();
        if terminated.exit_code == 0
            && let Ok(answer) = serde_json::from_str::<Answer>(message)
        {
            return Some(Ok(answer));
        }
        let mut why = format!(
            "its container ended with exit code {}",
            terminated.exit_code
        );
        if terminated.exit_code == USAGE {
            why.push_str(&format!(
                ", so {image} has no tenir check-bucket: it is an older Tenir than this one"
            ));
        }
        if !message.is_empty() {
            why.push_str(&format!(": {message}"));
        }
        return Some(Err(why));
    }
    if let Some(waiting) = state.and_then(|s| s.waiting.as_ref())
        && let Some(reason) = waiting.reason.as_deref()
        && STUCK.contains(&reason)
    {
        let message = waiting.message.as_deref().unwrap_or_default();
        return Some(Err(if reason.contains("Image") {
            format!("the nodes could not pull {image}: {reason}: {message}")
        } else {
            format!("its container could not start: {reason}: {message}")
        }));
    }
    if status.phase.as_deref() == Some("Failed") {
        return Some(Err(format!(
            "its pod failed: {}: {}",
            status.reason.as_deref().unwrap_or("no reason given"),
            status.message.as_deref().unwrap_or_default()
        )));
    }
    None
}

/// What the pod was waiting on, for a check that did not end in time.
fn waiting_on(pod: &Pod) -> String {
    let Some(status) = pod.status.as_ref() else {
        return String::new();
    };
    let unscheduled = status
        .conditions
        .iter()
        .flatten()
        .find(|c| c.type_ == "PodScheduled" && c.status == "False");
    if let Some(condition) = unscheduled {
        return format!(
            ": it was not scheduled: {}",
            condition.message.as_deref().unwrap_or("no reason given")
        );
    }
    let waiting = status
        .container_statuses
        .iter()
        .flatten()
        .find_map(|c| c.state.as_ref()?.waiting.as_ref()?.reason.clone());
    match (waiting, status.phase.as_deref()) {
        (Some(reason), _) => format!(": its container waited: {reason}"),
        (None, Some(phase)) => format!(": it was {phase}"),
        (None, None) => String::new(),
    }
}

/// The error the cluster gave, without the request's body.
fn said(error: &kube::Error) -> String {
    match error {
        kube::Error::Api(status) => status.message.clone(),
        other => other.to_string(),
    }
}

fn metadata() -> ObjectMeta {
    ObjectMeta {
        generate_name: Some(format!("{NAME}-")),
        namespace: Some(NAMESPACE.to_owned()),
        labels: Some(
            [
                ("app.kubernetes.io/name".to_owned(), NAME.to_owned()),
                (
                    "app.kubernetes.io/managed-by".to_owned(),
                    "tenir".to_owned(),
                ),
            ]
            .into(),
        ),
        ..ObjectMeta::default()
    }
}

/// The check's own Secret of the keys, which the pod reads as its environment.
fn keys_secret(keys: &Keys) -> Secret {
    Secret {
        metadata: metadata(),
        type_: Some("Opaque".to_owned()),
        data: Some(keys.data()),
        ..Secret::default()
    }
}

/// The Secret the nodes pull the pod's image with.
fn pull_secret(config: &str) -> Secret {
    Secret {
        metadata: metadata(),
        type_: Some("kubernetes.io/dockerconfigjson".to_owned()),
        data: Some(
            [(
                ".dockerconfigjson".to_owned(),
                ByteString(config.as_bytes().to_vec()),
            )]
            .into(),
        ),
        ..Secret::default()
    }
}

/// The pod: `tenir check-bucket` once, as a user that is not root, with no
/// account token, no privilege and a read-only root file system, as the
/// `restricted` Pod Security Standard asks.
fn pod(image: &str, bucket: &Bucket, keys: &str, pull: Option<&str>) -> Pod {
    let mut spec = json!({
        "restartPolicy": "Never",
        "activeDeadlineSeconds": LIMIT.as_secs(),
        "automountServiceAccountToken": false,
        "enableServiceLinks": false,
        "securityContext": {
            "runAsNonRoot": true,
            "runAsUser": USER,
            "runAsGroup": USER,
            "seccompProfile": { "type": "RuntimeDefault" },
        },
        "containers": [{
            "name": CONTAINER,
            "image": image,
            "args": [
                "check-bucket",
                "--endpoint", bucket.endpoint.trim_end_matches('/'),
                "--bucket", bucket.bucket,
                "--region", bucket.region,
                "--answer-file", ANSWER_FILE,
            ],
            "envFrom": [{ "secretRef": { "name": keys } }],
            "terminationMessagePath": ANSWER_FILE,
            "terminationMessagePolicy": "FallbackToLogsOnError",
            "resources": {
                "requests": { "cpu": "10m", "memory": "32Mi" },
                "limits": { "memory": "128Mi" },
            },
            "securityContext": {
                "allowPrivilegeEscalation": false,
                "readOnlyRootFilesystem": true,
                "capabilities": { "drop": ["ALL"] },
            },
        }],
    });
    if let Some(pull) = pull {
        spec["imagePullSecrets"] = json!([{ "name": pull }]);
    }
    Pod {
        metadata: metadata(),
        spec: Some(serde_json::from_value(spec).expect("a pod's spec")),
        ..Pod::default()
    }
}

/// Removes the pods and Secrets of checks older than `age`, which a check
/// cut short left. Best effort: a check that cannot list them may still run.
async fn sweep(pods: &Api<Pod>, secrets: &Api<Secret>, age: Duration) {
    // The cluster's timestamps are of the jiff that k8s-openapi names.
    use k8s_openapi::jiff::{SignedDuration, Timestamp};
    let Ok(age) = SignedDuration::try_from(age) else {
        return;
    };
    let Ok(before) = Timestamp::now().checked_sub(age) else {
        return;
    };
    let ours = ListParams::default().labels(&format!("app.kubernetes.io/name={NAME}"));
    let old = |metadata: &ObjectMeta| {
        let created = metadata.creation_timestamp.as_ref().map(|t| t.0);
        created.is_some_and(|created| created < before)
    };
    if let Ok(list) = pods.list(&ours).await {
        for pod in list.items.iter().filter(|p| old(&p.metadata)) {
            let _ = pods
                .delete(pod.metadata.name.as_deref().unwrap_or_default(), &now())
                .await;
        }
    }
    if let Ok(list) = secrets.list(&ours).await {
        for secret in list.items.iter().filter(|s| old(&s.metadata)) {
            let _ = secrets
                .delete(
                    secret.metadata.name.as_deref().unwrap_or_default(),
                    &DeleteParams::default(),
                )
                .await;
        }
    }
}

fn now() -> DeleteParams {
    DeleteParams {
        grace_period_seconds: Some(0),
        ..DeleteParams::default()
    }
}

/// Removes what the check made; what could not be removed, and how to.
async fn remove(pods: &Api<Pod>, secrets: &Api<Secret>, made: &Made) -> Option<String> {
    let mut left = Vec::new();
    if let Some(name) = &made.pod
        && let Err(e) = pods.delete(name, &now()).await
        && !gone(&e)
    {
        left.push(format!("the pod {NAMESPACE}/{name}: {}", said(&e)));
    }
    for name in &made.secrets {
        if let Err(e) = secrets.delete(name, &DeleteParams::default()).await
            && !gone(&e)
        {
            left.push(format!("the Secret {NAMESPACE}/{name}: {}", said(&e)));
        }
    }
    (!left.is_empty()).then(|| {
        format!(
            "the bucket's check could not remove {}; kubectl -n {NAMESPACE} delete pod,secret -l app.kubernetes.io/name={NAME} removes them",
            left.join("; ")
        )
    })
}

fn gone(error: &kube::Error) -> bool {
    matches!(error, kube::Error::Api(status) if status.code == 404)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use wiremock::matchers::{method, path_regex};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    use super::*;

    const ACCESS: &str = "TENIRSTANDINACCESS";
    const SECRET: &str = "tenir/stand-in/secret+KEY";
    const IMAGE: &str = "registry.example/acme/tenir:0.8.0@sha256:0";

    fn keys() -> Keys {
        Keys::parse(&format!(
            "AWS_ACCESS_KEY_ID={ACCESS}\nAWS_SECRET_ACCESS_KEY={SECRET}\n"
        ))
        .expect("keys")
    }

    fn bucket() -> Bucket {
        Bucket {
            endpoint: "http://rustfs.rustfs.svc:9000/".to_owned(),
            bucket: "snapshots".to_owned(),
            region: "us-east-1".to_owned(),
            keys: "/nowhere/keys.env".into(),
        }
    }

    /// Says where a key shows, never the text that holds it.
    fn holds_no_keys(text: &str, what: &str) {
        assert!(
            !text.contains(ACCESS) && !text.contains(SECRET),
            "a key shows in {what}"
        );
    }

    #[test]
    fn the_pod_runs_check_bucket_with_the_keys_from_its_secret_alone() {
        let pod = pod(IMAGE, &bucket(), "tenir-bucket-check-abcde", None);
        let shown = serde_json::to_value(&pod).expect("json");
        holds_no_keys(&shown.to_string(), "the pod");
        assert_eq!(shown["metadata"]["generateName"], "tenir-bucket-check-");
        assert_eq!(shown["metadata"]["namespace"], "default");
        assert_eq!(
            shown["metadata"]["labels"]["app.kubernetes.io/name"],
            "tenir-bucket-check"
        );
        let spec = &shown["spec"];
        assert_eq!(spec["restartPolicy"], "Never");
        assert_eq!(spec["activeDeadlineSeconds"], 120);
        assert_eq!(spec["automountServiceAccountToken"], false);
        assert_eq!(spec["securityContext"]["runAsNonRoot"], true);
        assert!(spec.get("imagePullSecrets").is_none(), "{spec}");
        let container = &spec["containers"][0];
        assert_eq!(container["image"], IMAGE);
        assert_eq!(
            container["args"],
            json!([
                "check-bucket",
                "--endpoint",
                "http://rustfs.rustfs.svc:9000",
                "--bucket",
                "snapshots",
                "--region",
                "us-east-1",
                "--answer-file",
                "/dev/termination-log",
            ])
        );
        assert_eq!(
            container["envFrom"],
            json!([{ "secretRef": { "name": "tenir-bucket-check-abcde" } }])
        );
        assert!(container.get("env").is_none(), "{container}");
        assert_eq!(
            container["terminationMessagePolicy"],
            "FallbackToLogsOnError"
        );
        assert_eq!(
            container["securityContext"]["allowPrivilegeEscalation"],
            false
        );
        assert_eq!(
            container["securityContext"]["capabilities"]["drop"],
            json!(["ALL"])
        );
    }

    #[test]
    fn a_pull_secret_is_named_only_when_given() {
        let pod = pod(IMAGE, &bucket(), "keys", Some("tenir-bucket-check-pull"));
        let shown = serde_json::to_value(&pod).expect("json");
        assert_eq!(
            shown["spec"]["imagePullSecrets"],
            json!([{ "name": "tenir-bucket-check-pull" }])
        );
        // What a Secret holds is compared, never printed.
        let pull = pull_secret(r#"{"auths":{}}"#);
        assert_eq!(
            pull.type_.as_deref(),
            Some("kubernetes.io/dockerconfigjson")
        );
        let config = pull.data.unwrap_or_default();
        assert!(
            config
                .get(".dockerconfigjson")
                .is_some_and(|held| held.0 == br#"{"auths":{}}"#),
            "the pull Secret does not hold the configuration given"
        );
    }

    #[test]
    fn the_keys_secret_holds_both_keys() {
        let made = keys_secret(&keys());
        assert_eq!(
            made.metadata.generate_name.as_deref(),
            Some("tenir-bucket-check-")
        );
        // What a Secret holds is compared, never printed.
        let held = made.data.unwrap_or_default();
        for (name, value) in [
            ("AWS_ACCESS_KEY_ID", ACCESS),
            ("AWS_SECRET_ACCESS_KEY", SECRET),
        ] {
            assert!(
                held.get(name).is_some_and(|v| v.0 == value.as_bytes()),
                "the Secret does not hold {name} as given"
            );
        }
    }

    fn seen(status: serde_json::Value) -> Pod {
        serde_json::from_value(json!({
            "apiVersion": "v1",
            "kind": "Pod",
            "metadata": { "name": "tenir-bucket-check-abcde", "namespace": "default" },
            "status": status,
        }))
        .expect("a pod")
    }

    fn terminated(code: i32, message: &str) -> Pod {
        seen(json!({
            "phase": if code == 0 { "Succeeded" } else { "Failed" },
            "containerStatuses": [{
                "name": "check", "image": IMAGE, "imageID": "", "ready": false, "restartCount": 0,
                "state": { "terminated": { "exitCode": code, "message": message } },
            }],
        }))
    }

    fn waiting(reason: &str, message: &str) -> Pod {
        seen(json!({
            "phase": "Pending",
            "containerStatuses": [{
                "name": "check", "image": IMAGE, "imageID": "", "ready": false, "restartCount": 0,
                "state": { "waiting": { "reason": reason, "message": message } },
            }],
        }))
    }

    #[test]
    fn the_answer_is_read_from_the_termination_message() {
        assert_eq!(
            ended(&terminated(0, r#"{"result":"answered"}"#), IMAGE),
            Some(Ok(Answer::Answered))
        );
        assert_eq!(
            ended(
                &terminated(0, r#"{"result":"unreachable","reason":"dns error"}"#),
                IMAGE
            ),
            Some(Ok(Answer::Unreachable {
                reason: "dns error".to_owned()
            }))
        );
    }

    #[test]
    fn a_pod_that_cannot_answer_says_why() {
        assert_eq!(
            ended(
                &terminated(64, "error: unrecognized subcommand 'check-bucket'"),
                IMAGE
            ),
            Some(Err(format!(
                "its container ended with exit code 64, so {IMAGE} has no tenir check-bucket: it is an older Tenir than this one: error: unrecognized subcommand 'check-bucket'"
            )))
        );
        assert_eq!(
            ended(
                &waiting("ImagePullBackOff", "Back-off pulling image"),
                IMAGE
            ),
            Some(Err(format!(
                "the nodes could not pull {IMAGE}: ImagePullBackOff: Back-off pulling image"
            )))
        );
        assert_eq!(
            ended(
                &waiting("CreateContainerConfigError", "secret not found"),
                IMAGE
            ),
            Some(Err(
                "its container could not start: CreateContainerConfigError: secret not found"
                    .to_owned()
            ))
        );
        let deadline = seen(json!({
            "phase": "Failed", "reason": "DeadlineExceeded", "message": "Pod was active on the node longer than the specified deadline",
        }));
        assert_eq!(
            ended(&deadline, IMAGE),
            Some(Err(
                "its pod failed: DeadlineExceeded: Pod was active on the node longer than the specified deadline"
                    .to_owned()
            ))
        );
    }

    #[test]
    fn a_pod_still_starting_has_not_ended() {
        assert_eq!(ended(&waiting("ContainerCreating", ""), IMAGE), None);
        assert_eq!(ended(&seen(json!({ "phase": "Pending" })), IMAGE), None);
        let unscheduled = seen(json!({
            "phase": "Pending",
            "conditions": [{ "type": "PodScheduled", "status": "False", "reason": "Unschedulable",
                             "message": "0/3 nodes are available: 3 Insufficient cpu." }],
        }));
        assert_eq!(ended(&unscheduled, IMAGE), None);
        assert_eq!(
            waiting_on(&unscheduled),
            ": it was not scheduled: 0/3 nodes are available: 3 Insufficient cpu."
        );
        assert_eq!(
            waiting_on(&waiting("ContainerCreating", "")),
            ": its container waited: ContainerCreating"
        );
    }

    /// A stand-in API server: it creates what is posted under a generated
    /// name, serves the pod as `status` says, and records every request.
    async fn api(status: serde_json::Value) -> (MockServer, Arc<Mutex<Vec<String>>>) {
        let server = MockServer::start().await;
        let requests: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen = requests.clone();
        let counter = Arc::new(Mutex::new(0u32));
        Mock::given(method("POST"))
            .respond_with(move |request: &Request| {
                let body = String::from_utf8_lossy(&request.body).into_owned();
                seen.lock()
                    .expect("requests")
                    .push(format!("POST {} {body}", request.url.path()));
                let mut object: serde_json::Value =
                    serde_json::from_slice(&request.body).expect("json");
                let mut n = counter.lock().expect("counter");
                *n += 1;
                let prefix = object["metadata"]["generateName"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                object["metadata"]["name"] = json!(format!("{prefix}{n}"));
                ResponseTemplate::new(201).set_body_json(object)
            })
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path_regex(
                "^/api/v1/namespaces/default/pods/tenir-bucket-check-[0-9]+$",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "apiVersion": "v1", "kind": "Pod",
                "metadata": { "name": "tenir-bucket-check", "namespace": "default" },
                "status": status,
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "apiVersion": "v1", "kind": "List", "metadata": {}, "items": [],
            })))
            .mount(&server)
            .await;
        let deleted = requests.clone();
        Mock::given(method("DELETE"))
            .respond_with(move |request: &Request| {
                deleted
                    .lock()
                    .expect("requests")
                    .push(format!("DELETE {}", request.url.path()));
                ResponseTemplate::new(200).set_body_json(json!({
                    "kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Success",
                }))
            })
            .mount(&server)
            .await;
        (server, requests)
    }

    fn in_cluster(server: &MockServer, pull: Option<&str>) -> InCluster {
        // A client needs the process's TLS provider, whichever test runs first.
        tenir_cluster::tls();
        let config = Config::new(server.uri().parse().expect("a URL"));
        InCluster {
            client: Client::try_from(config).expect("a client"),
            image: IMAGE.to_owned(),
            pull: pull.map(str::to_owned),
        }
    }

    #[tokio::test]
    async fn the_cluster_s_answer_is_kept_and_the_pod_and_its_secret_removed() {
        let (server, requests) = api(json!({
            "phase": "Succeeded",
            "containerStatuses": [{
                "name": "check", "image": IMAGE, "imageID": "", "ready": false, "restartCount": 0,
                "state": { "terminated": { "exitCode": 0, "message": "{\"result\":\"answered\"}" } },
            }],
        }))
        .await;
        let (from, left) = run(
            &in_cluster(&server, None),
            &bucket(),
            &keys(),
            Duration::from_secs(5),
            Duration::from_millis(10),
        )
        .await;
        assert_eq!(
            from,
            FromCluster::Asked {
                answer: Answer::Answered
            }
        );
        assert_eq!(left, None);
        let requests = requests.lock().expect("requests");
        let lines: Vec<String> = requests
            .iter()
            .map(|r| r.splitn(3, ' ').take(2).collect::<Vec<_>>().join(" "))
            .collect();
        assert_eq!(
            lines,
            [
                "POST /api/v1/namespaces/default/secrets",
                "POST /api/v1/namespaces/default/pods",
                "DELETE /api/v1/namespaces/default/pods/tenir-bucket-check-2",
                "DELETE /api/v1/namespaces/default/secrets/tenir-bucket-check-1",
            ]
        );
        // The keys go in the Secret's body alone.
        for request in requests.iter().skip(1) {
            holds_no_keys(request, "a request after the Secret's");
        }
    }

    #[tokio::test]
    async fn a_pod_whose_image_cannot_be_pulled_fails_and_is_removed_with_both_secrets() {
        let (server, requests) = api(json!({
            "phase": "Pending",
            "containerStatuses": [{
                "name": "check", "image": IMAGE, "imageID": "", "ready": false, "restartCount": 0,
                "state": { "waiting": { "reason": "ErrImagePull", "message": "unauthorized" } },
            }],
        }))
        .await;
        // The pull Secret is made second, so the pod is the third object.
        let (from, _) = run(
            &in_cluster(&server, Some(r#"{"auths":{}}"#)),
            &bucket(),
            &keys(),
            Duration::from_secs(5),
            Duration::from_millis(10),
        )
        .await;
        let requests = requests.lock().expect("requests");
        assert_eq!(
            from,
            FromCluster::Failed {
                reason: format!("the nodes could not pull {IMAGE}: ErrImagePull: unauthorized")
            }
        );
        let pod = requests
            .iter()
            .find(|r| r.starts_with("POST /api/v1/namespaces/default/pods "))
            .expect("the pod");
        assert!(
            pod.contains(r#""imagePullSecrets":[{"name":"tenir-bucket-check-2"}]"#),
            "{pod}"
        );
        let deletes: Vec<&String> = requests
            .iter()
            .filter(|r| r.starts_with("DELETE"))
            .collect();
        assert_eq!(
            deletes,
            [
                "DELETE /api/v1/namespaces/default/pods/tenir-bucket-check-3",
                "DELETE /api/v1/namespaces/default/secrets/tenir-bucket-check-1",
                "DELETE /api/v1/namespaces/default/secrets/tenir-bucket-check-2",
            ]
        );
    }
}
