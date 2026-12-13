// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A draft on a cluster without a platform rests on the image's inspection
//! alone, which the keeper reads where it reaches the registry itself: at the
//! endpoint that `--registry-endpoint` names, as on kind, where the keeper's
//! Deployment and the pods reach `localhost:5001` at
//! `http://kind-registry:5000`. A keeper outside the cluster, as in the
//! suite, reads at the registry's name, and only its Jobs use theirs. The
//! cluster and the registry are both fakes here, and the registry's own name
//! resolves nowhere, so the image can be read only at an endpoint.

use std::collections::BTreeMap;

use serde_json::json;
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tenir_cluster::{Reader, Scope, Writer};
use tenir_githost::{ChangeRef, Revision};
use tenir_keeper::declare::Declaration;
use tenir_keeper::trial::{ClusterTrials, Progress, TrialSettings, Trials};
use tenir_oci::registry::CredentialSource;
use tenir_record::values::WorkloadRef;
use tenir_record::workload::Workload;
use tenir_record::{Name, Snapshot};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// A registry name that no resolver knows, so that only its endpoint reaches it.
const REGISTRY: &str = "registry.invalid:5001";
const IMAGE: &str = "registry.invalid:5001/acme/notes-agent:1.0";

fn digest(bytes: &[u8]) -> String {
    let hex: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("sha256:{hex}")
}

/// A cluster with one arm64 node.
async fn cluster() -> MockServer {
    let server = MockServer::start().await;
    let node_info = json!({
        "architecture": "arm64",
        "bootID": "", "containerRuntimeVersion": "", "kernelVersion": "",
        "kubeProxyVersion": "", "kubeletVersion": "", "machineID": "",
        "operatingSystem": "linux", "osImage": "", "systemUUID": "",
    });
    Mock::given(method("GET"))
        .and(path("/api/v1/nodes"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "apiVersion": "v1",
            "kind": "NodeList",
            "metadata": { "resourceVersion": "1" },
            "items": [{
                "metadata": { "name": "lab-control-plane" },
                "status": { "nodeInfo": node_info },
            }],
        })))
        .mount(&server)
        .await;
    server
}

/// A registry with one image for linux/arm64 under `acme/notes-agent:1.0`,
/// and the image's manifest digest.
async fn registry() -> (MockServer, String) {
    registry_signed(None).await
}

/// The same registry, answering only requests signed with `auth`, an
/// `Authorization` header, when it is given.
async fn registry_signed(auth: Option<&str>) -> (MockServer, String) {
    registry_of(
        auth,
        json!({
            "architecture": "arm64",
            "os": "linux",
            "config": { "Entrypoint": ["/agent"] },
            "rootfs": { "type": "layers", "diff_ids": [] },
        }),
    )
    .await
}

/// The same registry, its image's configuration `config`.
async fn registry_of(auth: Option<&str>, config: serde_json::Value) -> (MockServer, String) {
    let server = MockServer::start().await;
    let signed = |builder: wiremock::MockBuilder| match auth {
        Some(auth) => builder.and(header("authorization", auth)),
        None => builder,
    };
    if auth.is_some() {
        Mock::given(wiremock::matchers::any())
            .respond_with(
                ResponseTemplate::new(401)
                    .insert_header("WWW-Authenticate", r#"Basic realm="stand-in""#),
            )
            .with_priority(10)
            .mount(&server)
            .await;
    }
    let config = serde_json::to_vec(&config).unwrap();
    let manifest = serde_json::to_vec(&json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "config": {
            "mediaType": "application/vnd.oci.image.config.v1+json",
            "digest": digest(&config),
            "size": config.len(),
        },
        "layers": [],
    }))
    .unwrap();
    let manifest_digest = digest(&manifest);
    signed(Mock::given(method("GET")).and(path("/v2/")))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    for reference in ["1.0", manifest_digest.as_str()] {
        signed(
            Mock::given(method("GET"))
                .and(path(format!("/v2/acme/notes-agent/manifests/{reference}"))),
        )
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "application/vnd.oci.image.manifest.v1+json")
                .insert_header("docker-content-digest", manifest_digest.as_str())
                .set_body_bytes(manifest.clone()),
        )
        .mount(&server)
        .await;
    }
    signed(Mock::given(method("GET")).and(path(format!(
        "/v2/acme/notes-agent/blobs/{}",
        digest(&config)
    ))))
    .respond_with(ResponseTemplate::new(200).set_body_bytes(config))
    .mount(&server)
    .await;
    (server, manifest_digest)
}

fn kubeconfig(dir: &TempDir, server: &MockServer) -> std::path::PathBuf {
    let config = json!({
        "apiVersion": "v1",
        "kind": "Config",
        "clusters": [{ "name": "lab", "cluster": { "server": server.uri() } }],
        "contexts": [{ "name": "lab", "context": { "cluster": "lab", "user": "keeper" } }],
        "users": [{ "name": "keeper", "user": { "token": "fake-keeper-token" } }],
        "current-context": "lab",
    });
    let file = dir.path().join("kubeconfig");
    std::fs::write(&file, serde_json::to_vec(&config).unwrap()).unwrap();
    file
}

/// A record with a charter for lab and no platform yet.
fn record() -> Snapshot {
    let charter = "kind: Charter
version: v1alpha1
cluster: lab
bot: tenir[bot]
people:
  ops: [avery]
  teams:
    growth: [alice]
mayRun:
  - { type: task, sandbox: gvisor }
allocations:
  growth: { cpu: \"2\", memory: 4Gi, atOnce: 2 }
  draft: { cpu: 250m, memory: 256Mi, atOnce: 1, expiresAfter: 72h }
reach:
  growth: { hosts: [api.github.com] }
authority:
  workload-same-version: alone
  platform-patch: alone
  platform-upgrade: ask
  platform-install: ask
  platform-swap: ask
  platform-remove: ask
  reach: ask
  allocation: ask
  team: ask
";
    let (record, errors) = Snapshot::from_files(BTreeMap::from([(
        "charter/lab.yaml".to_owned(),
        charter.as_bytes().to_vec(),
    )]));
    assert!(errors.is_empty(), "{errors:#?}");
    record
}

fn declaration() -> Declaration {
    declaration_of("task")
}

fn declaration_of(kind: &str) -> Declaration {
    let declared = format!(
        "kind: Workload\nversion: v1alpha1\ntype: {kind}\nteam: growth\nimage: {IMAGE}\nreach: {{ hosts: [api.github.com] }}\n"
    );
    Declaration {
        change: ChangeRef {
            number: 7,
            branch: "declare/growth/notes".into(),
        },
        workload: WorkloadRef::parse("growth/notes").unwrap(),
        author: "alice".into(),
        head: Revision("0000000000000000000000000000000000000000".into()),
        image: IMAGE.into(),
        declared: tenir_record::parse::from_yaml::<Workload>(&declared).unwrap(),
    }
}

/// The keeper's progress on the declaration, with its own endpoints and its
/// Jobs', each mapping the registry to `keeper` or `jobs` when set.
async fn advance(keeper: Option<&MockServer>, jobs: Option<&MockServer>) -> Progress {
    advance_reading(keeper, jobs, CredentialSource::None).await
}

/// The same, the keeper reading the registry with `read`.
async fn advance_reading(
    keeper: Option<&MockServer>,
    jobs: Option<&MockServer>,
    read: CredentialSource,
) -> Progress {
    advance_declared(keeper, jobs, read, &declaration()).await
}

async fn advance_declared(
    keeper: Option<&MockServer>,
    jobs: Option<&MockServer>,
    read: CredentialSource,
    declaration: &Declaration,
) -> Progress {
    let cluster = cluster().await;
    let dir = TempDir::new().unwrap();
    let kubeconfig = kubeconfig(&dir, &cluster);
    let reader = Reader::from_kubeconfig(&kubeconfig, None).await.unwrap();
    let writer = Writer::from_kubeconfig(&kubeconfig, None, Scope::tenir())
        .await
        .unwrap();
    let at = |server: &MockServer| {
        let host = server.uri().strip_prefix("http://").unwrap().to_owned();
        vec![format!("{REGISTRY}=http://{host}").parse().unwrap()]
    };
    let mut settings = TrialSettings::new("ghcr.io/tenir-dev/tenir:test", "http://ax.invalid");
    settings.endpoints = keeper.map(at).unwrap_or_default();
    settings.job_endpoints = jobs.map(at).unwrap_or_default();
    settings.registry_read = read;
    let trials = ClusterTrials {
        reader,
        writer,
        settings,
    };
    trials
        .advance(declaration, &record(), &Name::new("lab").unwrap())
        .await
}

#[tokio::test]
async fn the_keeper_inspects_a_declared_image_at_its_own_endpoint() {
    // The Jobs' endpoint leads elsewhere: the keeper must not read there.
    let (elsewhere, _) = registry().await;
    let (registry, manifest_digest) = registry().await;
    let progress = advance(Some(&registry), Some(&elsewhere)).await;

    let Progress::Done(found) = progress else {
        panic!("a cluster without a platform has no trial to wait for: {progress:?}");
    };
    let inspection = found
        .inspection
        .as_ref()
        .unwrap_or_else(|| panic!("the image was not read: {:#?}", found.notes));
    // The pinned reference keeps the registry's own name, as the nodes pull it.
    assert_eq!(
        inspection.pinned,
        format!("{REGISTRY}/acme/notes-agent@{manifest_digest}")
    );
    assert_eq!(inspection.reference, IMAGE);
    assert_eq!(inspection.argv(), ["/agent"]);
    assert!(
        registry
            .received_requests()
            .await
            .is_some_and(|r| !r.is_empty()),
        "the registry was not asked"
    );
    assert!(
        elsewhere
            .received_requests()
            .await
            .is_some_and(|r| r.is_empty()),
        "the keeper read at its Jobs' endpoint"
    );
}

/// The suite's keeper runs outside the cluster: with only its Jobs' endpoint
/// set, it reads at the registry's name, which resolves nowhere here.
#[tokio::test]
async fn the_keeper_does_not_inspect_at_its_jobs_endpoint() {
    let (jobs, _) = registry().await;
    let progress = advance(None, Some(&jobs)).await;

    let Progress::Done(found) = progress else {
        panic!("a cluster without a platform has no trial to wait for: {progress:?}");
    };
    assert!(
        found.inspection.is_none(),
        "the image was read: {:#?}",
        found.notes
    );
    assert!(
        found
            .notes
            .iter()
            .any(|n| n.starts_with("Tenir could not read the image")),
        "{:#?}",
        found.notes
    );
    assert!(
        jobs.received_requests().await.is_some_and(|r| r.is_empty()),
        "the keeper read at its Jobs' endpoint"
    );
}

/// A private registry: the keeper reads the declared image with the pull
/// credentials of the Secret tenir-registry-read, mounted as a file, and
/// without them it cannot.
#[tokio::test]
async fn the_keeper_reads_a_private_registry_with_the_read_secret_s_file() {
    use base64::Engine as _;
    let pair = base64::engine::general_purpose::STANDARD.encode("reader:read-token-0123456789");
    let (registry, _) = registry_signed(Some(&format!("Basic {pair}"))).await;
    let dir = TempDir::new().unwrap();
    let file = dir.path().join(".dockerconfigjson");
    std::fs::write(
        &file,
        json!({ "auths": { REGISTRY: { "auth": pair } } }).to_string(),
    )
    .unwrap();

    let progress =
        advance_reading(Some(&registry), None, CredentialSource::File(file.clone())).await;
    let Progress::Done(found) = progress else {
        panic!("{progress:?}");
    };
    assert!(
        found.inspection.is_some(),
        "the image was not read: {:#?}",
        found.notes
    );

    let progress = advance(Some(&registry), None).await;
    let Progress::Done(found) = progress else {
        panic!("{progress:?}");
    };
    assert!(found.inspection.is_none(), "read without credentials");
    let notes = format!("{:?}", found.notes);
    assert!(!notes.contains("read-token-0123456789"), "{notes}");
}

/// With a charter that names no registry the keeper reads an agent's image
/// itself, and an image config of another platform whose `os` holds a
/// newline, a mention and 100,000 characters gives a reason that is fenced,
/// on one quoted line and bounded (second review, finding 1).
#[tokio::test]
async fn an_agent_image_of_another_platform_gives_a_fenced_and_bounded_reason() {
    let os = format!(
        "li\nnux @octocat [click](https://example.com) {}",
        "o".repeat(100_000)
    );
    let (registry, _) = registry_of(
        None,
        json!({
            "architecture": "arm64",
            "os": os,
            "config": { "Entrypoint": ["/agent"] },
            "rootfs": { "type": "layers", "diff_ids": [] },
        }),
    )
    .await;
    let progress = advance_declared(
        Some(&registry),
        None,
        CredentialSource::None,
        &declaration_of("agent"),
    )
    .await;
    let Progress::Done(found) = progress else {
        panic!("no trial to wait for: {progress:?}");
    };
    let why = found.unread.expect("the image was not read");
    assert!(
        why.starts_with("Tenir could not read the image:\n\n```text\n") && why.ends_with("\n```"),
        "{why}"
    );
    assert!(
        why.chars().count() < 4600,
        "{} characters",
        why.chars().count()
    );
    let inside = &why["Tenir could not read the image:\n\n```text\n".len()..why.len() - 4];
    assert!(!inside.contains('`'), "the fence stays closed: {why}");
    assert_eq!(inside.lines().count(), 1, "one line: {why}");
    assert!(inside.contains("li\\nnux @octocat"), "{why}");
}
