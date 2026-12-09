// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The wrap and its check against a real registry: `TENIR_TEST_REGISTRY`
//! names one, such as `localhost:5000`. They are ignored unless asked for:
//! ci.yml and `suite/live.sh` run them with a registry, and without one they
//! fail.
//!
//! The owners' images are two typical ones: a static agent on an empty
//! base, an OCI image of one layer, and a Python agent shaped like
//! `python:3.12-slim`, a Docker image of four layers with a history. The
//! runner layer's artifact is shaped as the AX pack's pipeline makes it: an
//! index of one single-layer image per architecture.

use std::time::{SystemTime, UNIX_EPOCH};

use oci_client::client::{ClientConfig, ClientProtocol};
use oci_client::secrets::RegistryAuth;
use oci_client::{Client, Reference, RegistryOperation};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tenir_oci::check::{Check, check};
use tenir_oci::inspect::inspect;
use tenir_oci::registry::CredentialSource;
use tenir_oci::wrap::{Endpoint, Wrap, WrapError, wrap};

const OCI_INDEX: &str = "application/vnd.oci.image.index.v1+json";
const OCI_MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
const OCI_CONFIG: &str = "application/vnd.oci.image.config.v1+json";
const OCI_GZIP: &str = "application/vnd.oci.image.layer.v1.tar+gzip";
const DOCKER_MANIFEST: &str = "application/vnd.docker.distribution.manifest.v2+json";
const DOCKER_CONFIG: &str = "application/vnd.docker.container.image.v1+json";
const DOCKER_GZIP: &str = "application/vnd.docker.image.rootfs.diff.tar.gzip";

/// The registry these tests push to. They are ignored unless it is named.
fn registry() -> String {
    std::env::var("TENIR_TEST_REGISTRY")
        .ok()
        .filter(|r| !r.is_empty())
        .expect("TENIR_TEST_REGISTRY names the registry these tests push to")
}

fn base(registry: &str, name: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    format!("{registry}/tenir-test/wrap-{name}-{nanos}")
}

fn client(registry: &str) -> Client {
    // rustls 0.23.48 deprecates ring for its lack of post-quantum key exchange; Tenir keeps ring.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    Client::new(ClientConfig {
        protocol: ClientProtocol::HttpsExcept(vec![registry.to_owned()]),
        ..ClientConfig::default()
    })
}

fn sha256(bytes: &[u8]) -> String {
    let hex: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("sha256:{hex}")
}

/// An image's parts: its layers' bytes, its run settings and its history.
struct Parts<'a> {
    docker: bool,
    arch: &'a str,
    layers: Vec<Vec<u8>>,
    run: Value,
    history: Option<Vec<&'a str>>,
}

/// Pushes an image from its parts and returns its manifest digest and size.
async fn push(client: &Client, reference: &str, parts: &Parts<'_>) -> (String, usize) {
    let (manifest_type, config_type, layer_type) = if parts.docker {
        (DOCKER_MANIFEST, DOCKER_CONFIG, DOCKER_GZIP)
    } else {
        (OCI_MANIFEST, OCI_CONFIG, OCI_GZIP)
    };
    let target: Reference = reference.parse().expect("reference");
    client
        .auth(&target, &RegistryAuth::Anonymous, RegistryOperation::Push)
        .await
        .expect("auth");
    let mut layers = Vec::new();
    let mut diff_ids = Vec::new();
    for data in &parts.layers {
        let digest = sha256(data);
        client
            .push_blob(&target, data.clone(), &digest)
            .await
            .expect("push a layer");
        layers.push(json!({ "mediaType": layer_type, "digest": digest, "size": data.len() }));
        diff_ids.push(sha256(&[data.as_slice(), b"-uncompressed"].concat()));
    }
    let mut config = json!({
        "architecture": parts.arch, "os": "linux", "config": parts.run,
        "rootfs": { "type": "layers", "diff_ids": diff_ids },
    });
    if let Some(history) = &parts.history {
        config["history"] = history
            .iter()
            .map(|step| json!({ "created": "2026-11-01T00:00:00Z", "created_by": step }))
            .collect();
    }
    let config = serde_json::to_vec(&config).expect("config");
    let config_digest = sha256(&config);
    client
        .push_blob(&target, config.clone(), &config_digest)
        .await
        .expect("push the config");
    let manifest = serde_json::to_vec(&json!({
        "schemaVersion": 2,
        "mediaType": manifest_type,
        "config": { "mediaType": config_type, "digest": config_digest, "size": config.len() },
        "layers": layers,
    }))
    .expect("manifest");
    client
        .push_manifest_raw(
            &target,
            manifest.clone(),
            http::HeaderValue::from_static(manifest_type),
        )
        .await
        .expect("push the manifest");
    (sha256(&manifest), manifest.len())
}

/// The runner layer's artifact: an index of one single-layer image per
/// architecture. Returns the layer's digest for each.
async fn push_runner(client: &Client, reference: &str) -> Vec<(String, String)> {
    let mut entries = Vec::new();
    let mut layers = Vec::new();
    for arch in ["amd64", "arm64"] {
        let layer = format!("usr/local/bin/ax-task-runner for {arch}").into_bytes();
        layers.push((arch.to_owned(), sha256(&layer)));
        let (digest, size) = push(
            client,
            &format!("{reference}-{arch}"),
            &Parts {
                docker: false,
                arch,
                layers: vec![layer],
                run: json!({}),
                history: None,
            },
        )
        .await;
        entries.push(json!({
            "mediaType": OCI_MANIFEST, "digest": digest, "size": size,
            "platform": { "os": "linux", "architecture": arch },
        }));
    }
    let index = serde_json::to_vec(&json!({
        "schemaVersion": 2, "mediaType": OCI_INDEX, "manifests": entries,
    }))
    .expect("index");
    client
        .push_manifest_raw(
            &reference.parse().expect("reference"),
            index,
            http::HeaderValue::from_static(OCI_INDEX),
        )
        .await
        .expect("push the index");
    layers
}

fn static_agent() -> Parts<'static> {
    Parts {
        docker: false,
        arch: "arm64",
        layers: vec![b"the static agent binary".to_vec()],
        run: json!({ "Entrypoint": ["/agent"], "Env": ["PATH=/"] }),
        history: Some(vec!["COPY agent /agent"]),
    }
}

fn python_agent() -> Parts<'static> {
    Parts {
        docker: true,
        arch: "arm64",
        layers: ["debian", "python", "pip", "agent.py"]
            .iter()
            .map(|l| format!("the {l} layer").into_bytes())
            .collect(),
        run: json!({ "Cmd": ["python3", "/agent.py"], "Env": ["PATH=/usr/local/bin:/usr/bin", "LANG=C.UTF-8"], "WorkingDir": "/work" }),
        history: Some(vec![
            "debian:bookworm-slim",
            "install python",
            "pip install",
            "COPY agent.py /agent.py",
        ]),
    }
}

#[ignore = "needs a registry at TENIR_TEST_REGISTRY: ci.yml and suite/live.sh run it"]
#[tokio::test]
async fn wraps_a_static_agent_and_a_python_image() {
    let registry = registry();
    let client = client(&registry);
    let base = base(&registry, "two");
    let runner = format!("{base}/packs/ax-runner-layer:test");
    let layers = push_runner(&client, &runner).await;
    let arm64_layer = &layers.iter().find(|(a, _)| a == "arm64").expect("arm64").1;
    let charter = format!("{base}/charter");

    for (name, tag, parts) in [
        ("static-agent", "base", static_agent()),
        ("python-agent", "3.12-slim", python_agent()),
    ] {
        let image = format!("{base}/owners/{name}:{tag}");
        let (digest, _) = push(&client, &image, &parts).await;
        let request = Wrap {
            image: &image,
            runner: &runner,
            to: &charter,
            architecture: "arm64",
            credentials: &CredentialSource::None,
            endpoints: &[],
        };

        let first = wrap(&request).await.expect("the wrap");
        assert_eq!(first.layer, *arm64_layer, "the arm64 runner layer");
        assert!(
            first.original.ends_with(&format!("@{digest}")),
            "{}",
            first.original
        );
        assert!(
            first.wrapped.starts_with(&format!(
                "{charter}/{name}:wrap-{}-{}@sha256:",
                &digest[7..23],
                &arm64_layer[7..23]
            )),
            "{}",
            first.wrapped
        );
        assert_eq!(
            first.copied,
            parts.layers.len() + 1,
            "every blob was copied"
        );

        let second = wrap(&request).await.expect("the wrap again");
        assert_eq!(
            second.digest, first.digest,
            "wrapping twice gives the same digest"
        );
        assert_eq!(second.copied, 0, "the blobs were there");

        let report = check(&Check {
            wrapped: &first.wrapped,
            original: &image,
            runner: &runner,
            architecture: "arm64",
            credentials: &CredentialSource::None,
            endpoints: &[],
        })
        .await
        .expect("the check");
        assert!(report.holds(), "{name}: {:?}", report.differences);
        // The original's own command, which a placement must run.
        assert_eq!(
            report.command,
            first.inspection.argv(),
            "{name}: the check reads the original's command"
        );
        let own = check(&Check {
            wrapped: &first.wrapped,
            original: &image,
            runner: &runner,
            architecture: "",
            credentials: &CredentialSource::None,
            endpoints: &[],
        })
        .await
        .expect("the check, for the wrapped image's own architecture");
        assert!(own.holds(), "{name}: {:?}", own.differences);

        let original = inspect(&image, "arm64", &CredentialSource::None, &[])
            .await
            .expect("the original");
        let wrapped = inspect(&first.wrapped, "arm64", &CredentialSource::None, &[])
            .await
            .expect("the wrapped image");
        assert_eq!(
            wrapped.argv(),
            original.argv(),
            "the command is the owner's"
        );
        assert_eq!(wrapped.env_names, original.env_names);
        assert_eq!(wrapped.working_dir, original.working_dir);
        assert_eq!(wrapped.layers, original.layers + 1);

        let again = wrap(&Wrap {
            image: &first.wrapped,
            ..request
        })
        .await
        .expect_err("a wrapped image");
        assert!(
            matches!(&again, WrapError::AlreadyWrapped { layer, .. } if layer == arm64_layer),
            "{again}"
        );
    }
}

#[ignore = "needs a registry at TENIR_TEST_REGISTRY: ci.yml and suite/live.sh run it"]
#[tokio::test]
async fn an_image_with_one_more_layer_fails_the_check() {
    let registry = registry();
    let client = client(&registry);
    let base = base(&registry, "extra");
    let runner = format!("{base}/packs/ax-runner-layer:test");
    push_runner(&client, &runner).await;
    let image = format!("{base}/owners/static-agent:base");
    push(&client, &image, &static_agent()).await;
    let wrapped = wrap(&Wrap {
        image: &image,
        runner: &runner,
        to: &format!("{base}/charter"),
        architecture: "arm64",
        credentials: &CredentialSource::None,
        endpoints: &[],
    })
    .await
    .expect("the wrap");

    let mut extra = static_agent();
    extra
        .layers
        .push(b"usr/local/bin/ax-task-runner for arm64".to_vec());
    extra.layers.push(b"one more layer".to_vec());
    assert_eq!(sha256(&extra.layers[1]), wrapped.layer, "the runner layer");
    let extra_layer = sha256(b"one more layer");
    let tampered = format!("{base}/charter/static-agent:extra");
    push(&client, &tampered, &extra).await;

    let report = check(&Check {
        wrapped: &tampered,
        original: &image,
        runner: &runner,
        architecture: "arm64",
        credentials: &CredentialSource::None,
        endpoints: &[],
    })
    .await
    .expect("the check");
    assert!(!report.holds());
    assert!(
        report.differences.contains(&format!(
            "layer 3, {extra_layer}, is one more than the original plus the runner layer"
        )),
        "{:?}",
        report.differences
    );
}

/// As in kind, where the charter's registry is `localhost:5001` for the nodes
/// and pods reach it elsewhere: references keep the registry's own name.
#[ignore = "needs a registry at TENIR_TEST_REGISTRY: ci.yml and suite/live.sh run it"]
#[tokio::test]
async fn a_registry_reached_at_an_endpoint() {
    let registry = registry();
    let client = client(&registry);
    let base = base(&registry, "endpoint");
    let runner = format!("{base}/packs/ax-runner-layer:test");
    push_runner(&client, &runner).await;
    let image = format!("{base}/owners/static-agent:base");
    push(&client, &image, &static_agent()).await;

    let named = |reference: &str| reference.replacen(&registry, "wrap.test:5001", 1);
    let endpoints = [format!("wrap.test:5001=http://{registry}")
        .parse::<Endpoint>()
        .expect("endpoint")];
    let wrapped = wrap(&Wrap {
        image: &named(&image),
        runner: &named(&runner),
        to: &named(&format!("{base}/charter")),
        architecture: "arm64",
        credentials: &CredentialSource::None,
        endpoints: &endpoints,
    })
    .await
    .expect("the wrap");
    assert!(
        wrapped.wrapped.starts_with("wrap.test:5001/")
            && wrapped.original.starts_with("wrap.test:5001/"),
        "{wrapped:?}"
    );
    let report = check(&Check {
        wrapped: &wrapped.wrapped,
        original: &named(&image),
        runner: &named(&runner),
        architecture: "arm64",
        credentials: &CredentialSource::None,
        endpoints: &endpoints,
    })
    .await
    .expect("the check");
    assert!(report.holds(), "{:?}", report.differences);
    let at = wrapped.wrapped.replacen("wrap.test:5001", &registry, 1);
    let found = inspect(&at, "arm64", &CredentialSource::None, &[])
        .await
        .expect("the wrapped image, at the registry's own address");
    assert_eq!(found.digest, wrapped.digest);
}
