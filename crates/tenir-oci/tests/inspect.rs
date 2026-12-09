// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Image inspection against a real registry: `TENIR_TEST_REGISTRY` names one,
//! such as `localhost:5000`. They are ignored unless asked for: ci.yml and
//! `suite/live.sh` run them with a registry, and without one they fail.

use std::time::{SystemTime, UNIX_EPOCH};

use oci_client::client::{ClientConfig, ClientProtocol, Config, ImageLayer};
use oci_client::manifest::{
    IMAGE_CONFIG_MEDIA_TYPE, IMAGE_LAYER_MEDIA_TYPE, ImageIndexEntry, OCI_IMAGE_INDEX_MEDIA_TYPE,
    OCI_IMAGE_MEDIA_TYPE, OciImageIndex, OciManifest, Platform,
};
use oci_client::secrets::RegistryAuth;
use oci_client::{Client, Reference};
use oci_spec::image::{Arch, Os};
use serde_json::json;
use tenir_oci::inspect::{InspectError, inspect};
use tenir_oci::registry::CredentialSource;

/// The registry these tests push to. They are ignored unless it is named.
fn registry() -> String {
    std::env::var("TENIR_TEST_REGISTRY")
        .ok()
        .filter(|r| !r.is_empty())
        .expect("TENIR_TEST_REGISTRY names the registry these tests push to")
}

fn repository(registry: &str, name: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    format!("{registry}/tenir-test/inspect-{name}-{nanos}")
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

/// Pushes a one-layer image for linux on `arch` and returns its manifest digest and size.
async fn push_image(
    client: &Client,
    reference: &str,
    arch: &str,
    run: serde_json::Value,
) -> (String, i64) {
    let reference: Reference = reference.parse().expect("reference");
    let config = json!({
        "architecture": arch, "os": "linux", "config": run,
        "rootfs": { "type": "layers", "diff_ids": [] },
    });
    let layer = ImageLayer::new(vec![0; 1024], IMAGE_LAYER_MEDIA_TYPE.to_owned(), None);
    let config = Config::new(
        serde_json::to_vec(&config).expect("config"),
        IMAGE_CONFIG_MEDIA_TYPE.to_owned(),
        None,
    );
    client
        .push(&reference, &[layer], config, &RegistryAuth::Anonymous, None)
        .await
        .expect("push the image");
    let (raw, digest) = client
        .pull_manifest_raw(
            &reference,
            &RegistryAuth::Anonymous,
            &[OCI_IMAGE_MEDIA_TYPE],
        )
        .await
        .expect("read the manifest back");
    (digest, i64::try_from(raw.len()).expect("size"))
}

/// Pushes an index of one image per architecture under `reference`.
async fn push_index(client: &Client, reference: &str, arches: &[(&str, Arch)]) {
    let mut manifests = Vec::new();
    for (name, arch) in arches {
        let (digest, size) = push_image(
            client,
            &format!("{reference}-{name}"),
            name,
            json!({ "Entrypoint": ["/agent"] }),
        )
        .await;
        manifests.push(ImageIndexEntry {
            media_type: OCI_IMAGE_MEDIA_TYPE.to_owned(),
            digest,
            size,
            platform: Some(Platform {
                architecture: arch.clone(),
                os: Os::Linux,
                os_version: None,
                os_features: None,
                variant: None,
                features: None,
            }),
            annotations: None,
            artifact_type: None,
        });
    }
    let index = OciManifest::ImageIndex(OciImageIndex {
        schema_version: 2,
        media_type: Some(OCI_IMAGE_INDEX_MEDIA_TYPE.to_owned()),
        manifests,
        artifact_type: None,
        annotations: None,
    });
    client
        .push_manifest(&reference.parse().expect("reference"), &index)
        .await
        .expect("push the index");
}

#[ignore = "needs a registry at TENIR_TEST_REGISTRY: ci.yml and suite/live.sh run it"]
#[tokio::test]
async fn an_image_for_one_platform() {
    let registry = registry();
    let client = client(&registry);
    let image = format!("{}:1.0", repository(&registry, "one"));
    let run = json!({ "Entrypoint": ["/agent"], "Cmd": ["--goal", "summarize"], "Env": ["PATH=/bin", "TOKEN=x"],
                      "WorkingDir": "/work", "User": "1000", "Labels": { "org.opencontainers.image.source": "https://example.net/agent" } });
    let (digest, _) = push_image(&client, &image, "arm64", run).await;

    let found = inspect(&image, "arm64", &CredentialSource::None, &[])
        .await
        .expect("inspection");
    assert_eq!(found.digest, digest, "the tag resolves to its digest");
    assert!(
        found.pinned.ends_with(&format!("@{digest}")),
        "{}",
        found.pinned
    );
    assert_eq!(found.index_digest, None);
    assert_eq!(found.argv(), ["/agent", "--goal", "summarize"]);
    assert_eq!(found.env_names, ["PATH", "TOKEN"]);
    assert_eq!(found.working_dir.as_deref(), Some("/work"));
    assert_eq!(found.user.as_deref(), Some("1000"));
    assert_eq!(
        found
            .labels
            .get("org.opencontainers.image.source")
            .map(String::as_str),
        Some("https://example.net/agent")
    );
    assert_eq!((found.layers, found.size), (1, 1024));

    let wrong = inspect(&image, "amd64", &CredentialSource::None, &[])
        .await
        .expect_err("arm64 only");
    assert!(
        matches!(&wrong, InspectError::NoPlatform { found, .. } if found == &["linux/arm64"]),
        "{wrong}"
    );
}

#[ignore = "needs a registry at TENIR_TEST_REGISTRY: ci.yml and suite/live.sh run it"]
#[tokio::test]
async fn an_image_for_several_platforms() {
    let registry = registry();
    let client = client(&registry);
    let index = format!("{}:2.0", repository(&registry, "several"));
    push_index(
        &client,
        &index,
        &[("amd64", Arch::Amd64), ("arm64", Arch::ARM64)],
    )
    .await;

    let found = inspect(&index, "arm64", &CredentialSource::None, &[])
        .await
        .expect("inspection");
    assert_eq!(found.architecture, "arm64");
    assert!(found.index_digest.is_some(), "the reference named an index");
    let arm = inspect(
        &format!("{index}-arm64"),
        "arm64",
        &CredentialSource::None,
        &[],
    )
    .await
    .expect("the arm64 image");
    assert_eq!(
        found.digest, arm.digest,
        "the index's arm64 entry is the arm64 image"
    );
}

#[ignore = "needs a registry at TENIR_TEST_REGISTRY: ci.yml and suite/live.sh run it"]
#[tokio::test]
async fn an_image_read_at_its_registry_s_endpoint() {
    let registry = registry();
    let client = client(&registry);
    let index = format!("{}:2.0", repository(&registry, "endpoint"));
    push_index(
        &client,
        &index,
        &[("amd64", Arch::Amd64), ("arm64", Arch::ARM64)],
    )
    .await;
    let reached = inspect(&index, "arm64", &CredentialSource::None, &[])
        .await
        .expect("inspection");
    // A name that resolves nowhere, which the endpoint reaches, as pods in
    // kind reach localhost:5001 at http://kind-registry:5000.
    let named = index.replacen(&registry, "registry.invalid:5001", 1);
    let endpoint = format!("registry.invalid:5001=http://{registry}")
        .parse()
        .expect("endpoint");

    let found = inspect(&named, "arm64", &CredentialSource::None, &[endpoint])
        .await
        .expect("inspection at the endpoint");
    assert_eq!(found.reference, named);
    assert_eq!(found.digest, reached.digest);
    assert_eq!(found.index_digest, reached.index_digest);
    let repository = named.rsplit_once(':').expect("a tag").0;
    assert_eq!(
        found.pinned,
        format!("{repository}@{}", reached.digest),
        "the pinned reference keeps the registry's own name"
    );
    let unreached = inspect(&named, "arm64", &CredentialSource::None, &[])
        .await
        .expect_err("without the endpoint, the name resolves nowhere");
    assert!(
        matches!(unreached, InspectError::Unreadable { .. }),
        "{unreached}"
    );
}

#[ignore = "needs a registry at TENIR_TEST_REGISTRY: ci.yml and suite/live.sh run it"]
#[tokio::test]
async fn an_image_without_the_clusters_architecture() {
    let registry = registry();
    let client = client(&registry);
    let index = format!("{}:3.0", repository(&registry, "amd64-only"));
    push_index(&client, &index, &[("amd64", Arch::Amd64)]).await;

    let error = inspect(&index, "arm64", &CredentialSource::None, &[])
        .await
        .expect_err("no arm64");
    assert!(
        matches!(&error, InspectError::NoPlatform { wanted, found, .. } if wanted == "arm64" && found == &["linux/amd64"]),
        "{error}"
    );
}

#[ignore = "needs a registry at TENIR_TEST_REGISTRY: ci.yml and suite/live.sh run it"]
#[tokio::test]
async fn an_image_without_a_command() {
    let registry = registry();
    let client = client(&registry);
    let image = format!("{}:1.0", repository(&registry, "no-command"));
    push_image(&client, &image, "arm64", json!({ "Env": ["PATH=/bin"] })).await;

    let error = inspect(&image, "arm64", &CredentialSource::None, &[])
        .await
        .expect_err("no command");
    assert!(matches!(error, InspectError::NoCommand { .. }), "{error}");
}

#[ignore = "needs a registry at TENIR_TEST_REGISTRY: ci.yml and suite/live.sh run it"]
#[tokio::test]
async fn a_missing_image() {
    let registry = registry();
    let image = format!("{}:none", repository(&registry, "missing"));
    let error = inspect(&image, "arm64", &CredentialSource::None, &[])
        .await
        .expect_err("missing");
    assert!(matches!(error, InspectError::Unreadable { .. }), "{error}");
}
