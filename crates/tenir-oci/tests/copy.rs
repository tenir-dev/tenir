// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The copy. What it refuses is shown against a stand-in registry, which
//! then shows that nothing was written. What it copies is shown against a
//! real registry, `TENIR_TEST_REGISTRY`, such as `localhost:5000`: those
//! tests are ignored unless asked for; ci.yml and `suite/live.sh` run them
//! with a `registry:3`, and without one they fail. So is the keeper's
//! reading of Tenir's releases where the copy put its image: the version
//! tags of the repository, over plain HTTP, as from inside kind.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use oci_client::client::{ClientConfig, ClientProtocol};
use oci_client::secrets::RegistryAuth;
use oci_client::{Client, Reference, RegistryOperation};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tenir_oci::copy::{CHUNK, Copied, CopyError, ImageCopy, copy, held, pin};
use tenir_oci::registry::{Access, CredentialSource};
use tenir_oci::releases::{Tagged, versions};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const OCI_INDEX: &str = "application/vnd.oci.image.index.v1+json";
const OCI_MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
const OCI_CONFIG: &str = "application/vnd.oci.image.config.v1+json";
const OCI_GZIP: &str = "application/vnd.oci.image.layer.v1.tar+gzip";
const DOCKER_MANIFEST: &str = "application/vnd.docker.distribution.manifest.v2+json";
const DOCKER_CONFIG: &str = "application/vnd.docker.container.image.v1+json";
const DOCKER_GZIP: &str = "application/vnd.docker.image.rootfs.diff.tar.gzip";

fn sha256(bytes: &[u8]) -> String {
    let hex: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("sha256:{hex}")
}

async fn copied(image: &str, to: &str, jobs: usize) -> Result<Copied, CopyError> {
    copy(&ImageCopy {
        image,
        to,
        tag: None,
        credentials: &CredentialSource::None,
        endpoints: &[],
        jobs,
    })
    .await
}

/// The copy of `image` to `to`, under `tag` too, as Tenir's own image goes.
async fn copied_under(image: &str, to: &str, tag: &str) -> Result<Copied, CopyError> {
    copy(&ImageCopy {
        image,
        to,
        tag: Some(tag),
        credentials: &CredentialSource::None,
        endpoints: &[],
        jobs: 4,
    })
    .await
}

// What the copy refuses, against a stand-in registry.

/// A stand-in registry that serves `manifests`, each under its path, and
/// answers any other read with 404.
async fn stand_in(manifests: &[(&str, &[u8], &str)]) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v2/"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    for (at, bytes, media_type) in manifests {
        Mock::given(method("GET"))
            .and(path(format!("/v2/acme/app/manifests/{at}")))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("Content-Type", *media_type)
                    .set_body_bytes(bytes.to_vec()),
            )
            .mount(&server)
            .await;
    }
    Mock::given(method("HEAD"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    server
}

/// What the stand-in received that would write.
async fn writes(server: &MockServer) -> Vec<String> {
    server
        .received_requests()
        .await
        .expect("requests are recorded")
        .into_iter()
        .filter(|r| !matches!(r.method.as_str(), "GET" | "HEAD"))
        .map(|r| format!("{} {}", r.method, r.url.path()))
        .collect()
}

fn host(server: &MockServer) -> String {
    server.uri().trim_start_matches("http://").to_owned()
}

fn index(entries: &[(&str, &str)]) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "schemaVersion": 2,
        "mediaType": OCI_INDEX,
        "manifests": entries.iter().map(|(digest, media_type)| json!({
            "mediaType": media_type, "digest": digest, "size": 100,
            "platform": { "os": "linux", "architecture": "arm64" },
        })).collect::<Vec<_>>(),
    }))
    .expect("index")
}

#[tokio::test]
async fn an_image_named_by_its_tag_alone_is_refused() {
    let error = copied("registry.test/acme/app:1.0", "registry.test/copy/app", 1)
        .await
        .expect_err("not pinned");
    assert!(matches!(error, CopyError::NotPinned { .. }), "{error}");
    assert!(
        error.to_string().contains("not pinned by a digest"),
        "{error}"
    );
}

#[tokio::test]
async fn a_manifest_that_is_not_its_digest_is_refused_and_nothing_is_written() {
    let served = br#"{"schemaVersion":2,"mediaType":"application/vnd.oci.image.manifest.v1+json","config":{"mediaType":"application/vnd.oci.image.config.v1+json","digest":"sha256:0000000000000000000000000000000000000000000000000000000000000000","size":2},"layers":[]}"#;
    let claimed = sha256(b"another manifest");
    let server = stand_in(&[(&claimed, served, OCI_MANIFEST)]).await;
    let registry = host(&server);
    let error = copied(
        &format!("{registry}/acme/app@{claimed}"),
        &format!("{registry}/copy/app"),
        2,
    )
    .await
    .expect_err("the digest does not match");
    assert!(
        matches!(&error, CopyError::Digest { wanted, found, .. }
            if *wanted == claimed && *found == sha256(served)),
        "{error}"
    );
    assert_eq!(writes(&server).await, Vec::<String>::new());
}

#[tokio::test]
async fn an_index_inside_an_index_is_refused_in_words_and_nothing_is_written() {
    let inner = index(&[]);
    let inner_digest = sha256(&inner);
    let outer = index(&[(&inner_digest, OCI_INDEX)]);
    let outer_digest = sha256(&outer);
    let server = stand_in(&[
        (&outer_digest, &outer, OCI_INDEX),
        (&inner_digest, &inner, OCI_INDEX),
    ])
    .await;
    let registry = host(&server);
    let error = copied(
        &format!("{registry}/acme/app@{outer_digest}"),
        &format!("{registry}/copy/app"),
        2,
    )
    .await
    .expect_err("an index of indexes");
    assert!(
        matches!(&error, CopyError::Nested { entry, .. } if *entry == inner_digest),
        "{error}"
    );
    assert!(
        error.to_string().contains("its index lists another index"),
        "{error}"
    );
    assert_eq!(writes(&server).await, Vec::<String>::new());
}

#[tokio::test]
async fn an_index_listed_as_an_image_is_refused_too() {
    let inner = index(&[]);
    let inner_digest = sha256(&inner);
    let outer = index(&[(&inner_digest, OCI_MANIFEST)]);
    let outer_digest = sha256(&outer);
    let server = stand_in(&[
        (&outer_digest, &outer, OCI_INDEX),
        (&inner_digest, &inner, OCI_INDEX),
    ])
    .await;
    let registry = host(&server);
    let error = copied(
        &format!("{registry}/acme/app@{outer_digest}"),
        &format!("{registry}/copy/app"),
        2,
    )
    .await
    .expect_err("an index of indexes");
    assert!(matches!(error, CopyError::Nested { .. }), "{error}");
    assert_eq!(writes(&server).await, Vec::<String>::new());
}

// Whether a registry holds an image, as the keeper looks before an upgrade.

#[tokio::test]
async fn a_registry_holds_an_image_by_its_digest_or_says_it_does_not() {
    let served = br#"{"schemaVersion":2,"mediaType":"application/vnd.oci.image.manifest.v1+json","config":{"mediaType":"application/vnd.oci.image.config.v1+json","digest":"sha256:0000000000000000000000000000000000000000000000000000000000000000","size":2},"layers":[]}"#;
    let there = sha256(served);
    let server = stand_in(&[(&there, served, OCI_MANIFEST)]).await;
    let registry = host(&server);
    let asked = |image: String| async move { held(&image, &CredentialSource::None, &[]).await };
    assert_eq!(
        asked(format!("{registry}/acme/app:1.0@{there}")).await,
        Access::Allowed {
            digest: there.clone()
        }
    );
    assert_eq!(
        asked(format!("{registry}/acme/app@{}", sha256(b"not copied yet"))).await,
        Access::Missing
    );
    assert!(
        matches!(asked(format!("{registry}/acme/app:1.0")).await,
            Access::Failed { reason } if reason.contains("not pinned")),
        "a tag alone says nothing of the image"
    );
    assert_eq!(writes(&server).await, Vec::<String>::new());

    // A registry that refuses the reader is not one without the image.
    let refuses = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(401))
        .mount(&refuses)
        .await;
    let image = format!("{}/acme/app@{there}", host(&refuses));
    assert!(
        matches!(asked(image).await, Access::Denied { .. }),
        "refused"
    );
}

// What the copy copies, against a real registry.

fn registry() -> String {
    std::env::var("TENIR_TEST_REGISTRY")
        .ok()
        .filter(|r| !r.is_empty())
        .expect("TENIR_TEST_REGISTRY names the registry these tests push to")
}

/// A repository no other test uses: the clock alone may give two tests
/// that start together the same time.
fn repository(registry: &str, name: &str) -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{registry}/tenir-test/copy-{name}-{nanos}-{n}")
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

/// Bytes that differ from one image to the next and do not repeat.
fn noise(seed: &str, size: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(size + 32);
    let mut block = Sha256::digest(seed.as_bytes()).to_vec();
    while out.len() < size {
        out.extend_from_slice(&block);
        block = Sha256::digest(&block).to_vec();
    }
    out.truncate(size);
    out
}

async fn push_blob(client: &Client, at: &Reference, data: &[u8]) -> Value {
    let digest = sha256(data);
    client
        .push_blob(at, data.to_vec(), &digest)
        .await
        .expect("push a blob");
    json!({ "digest": digest, "size": data.len() })
}

/// Pushes one image of `layers` for `arch`, and gives its manifest's
/// digest, bytes and media type.
async fn push_image(
    client: &Client,
    repository: &str,
    arch: &str,
    layers: &[Vec<u8>],
    docker: bool,
) -> (String, Vec<u8>, &'static str) {
    let (manifest_type, config_type, layer_type) = if docker {
        (DOCKER_MANIFEST, DOCKER_CONFIG, DOCKER_GZIP)
    } else {
        (OCI_MANIFEST, OCI_CONFIG, OCI_GZIP)
    };
    let at: Reference = format!("{repository}:{arch}").parse().expect("reference");
    client
        .auth(&at, &RegistryAuth::Anonymous, RegistryOperation::Push)
        .await
        .expect("auth");
    let mut descriptors = Vec::new();
    for layer in layers {
        let mut descriptor = push_blob(client, &at, layer).await;
        descriptor["mediaType"] = json!(layer_type);
        descriptors.push(descriptor);
    }
    let config = serde_json::to_vec(&json!({
        "architecture": arch, "os": "linux",
        "rootfs": { "type": "layers", "diff_ids": layers.iter().map(|l| sha256(l)).collect::<Vec<_>>() },
    }))
    .expect("config");
    let mut config_descriptor = push_blob(client, &at, &config).await;
    config_descriptor["mediaType"] = json!(config_type);
    let manifest = serde_json::to_vec(&json!({
        "schemaVersion": 2, "mediaType": manifest_type,
        "config": config_descriptor, "layers": descriptors,
    }))
    .expect("manifest");
    client
        .push_manifest_raw(
            &at,
            manifest.clone(),
            http::HeaderValue::from_static(manifest_type),
        )
        .await
        .expect("push the manifest");
    (sha256(&manifest), manifest, manifest_type)
}

/// An index of an amd64 and an arm64 image that share their first layer;
/// the arm64 one also has a layer of several chunks. Pushed under `tag`.
/// Gives the index's digest and bytes, and its images' digests.
async fn push_index(
    client: &Client,
    repository: &str,
    tag: &str,
) -> (String, Vec<u8>, Vec<String>) {
    let shared = noise(&format!("{repository} shared"), 1000);
    let big = noise(&format!("{repository} big"), 2 * CHUNK + 12_345);
    let amd64 = push_image(
        client,
        repository,
        "amd64",
        &[shared.clone(), noise(&format!("{repository} amd64"), 3000)],
        false,
    )
    .await;
    let arm64 = push_image(client, repository, "arm64", &[shared, big], false).await;
    let entries: Vec<Value> = [("amd64", &amd64), ("arm64", &arm64)]
        .iter()
        .map(|(arch, (digest, bytes, media_type))| {
            json!({ "mediaType": media_type, "digest": digest, "size": bytes.len(),
                    "platform": { "os": "linux", "architecture": arch } })
        })
        .collect();
    let index = serde_json::to_vec(&json!({
        "schemaVersion": 2, "mediaType": OCI_INDEX, "manifests": entries,
    }))
    .expect("index");
    let at: Reference = format!("{repository}:{tag}").parse().expect("reference");
    client
        .push_manifest_raw(
            &at,
            index.clone(),
            http::HeaderValue::from_static(OCI_INDEX),
        )
        .await
        .expect("push the index");
    (sha256(&index), index, vec![amd64.0, arm64.0])
}

async fn manifest_at(client: &Client, reference: &str) -> Vec<u8> {
    let at: Reference = reference.parse().expect("reference");
    client
        .pull_manifest_raw(
            &at,
            &RegistryAuth::Anonymous,
            &[OCI_INDEX, OCI_MANIFEST, DOCKER_MANIFEST],
        )
        .await
        .expect("the manifest is there")
        .0
        .to_vec()
}

#[tokio::test]
#[ignore = "needs a registry: TENIR_TEST_REGISTRY"]
async fn an_index_goes_whole_and_keeps_its_digest_and_a_second_copy_copies_nothing() {
    let registry = registry();
    let client = client(&registry);
    let from = repository(&registry, "from");
    let to = repository(&registry, "to");
    let (digest, index, images) = push_index(&client, &from, "1.0").await;
    let image = format!("{from}:1.0@{digest}");

    let first = copied(&image, &to, 4).await.expect("the copy");
    assert_eq!(first.digest, digest);
    assert_eq!(first.to, format!("{to}@{digest}"));
    assert!(!first.already_there);
    assert_eq!(first.manifests, 3, "the two images, then the index");
    assert_eq!(
        first.blobs, 5,
        "two configs, the shared layer counted once, and one layer of each image's own"
    );
    assert_eq!(first.copied, 5);
    let sizes = 1000 + 3000 + (2 * CHUNK + 12_345) as u64;
    assert!(first.bytes_copied > sizes, "{}", first.bytes_copied);

    assert_eq!(
        manifest_at(&client, &first.to).await,
        index,
        "the same index, byte for byte"
    );
    for entry in &images {
        assert_eq!(
            manifest_at(&client, &format!("{to}@{entry}")).await,
            manifest_at(&client, &format!("{from}@{entry}")).await,
        );
    }
    // The big layer reads back whole: its digest is checked as it streams.
    let arm64: Value =
        serde_json::from_slice(&manifest_at(&client, &format!("{to}@{}", images[1])).await)
            .expect("manifest");
    let big = arm64["layers"][1]["digest"].as_str().expect("digest");
    let mut out = Vec::new();
    client
        .pull_blob(&to.parse::<Reference>().expect("reference"), big, &mut out)
        .await
        .expect("the layer is there");
    assert_eq!(out.len(), 2 * CHUNK + 12_345);

    let second = copied(&image, &to, 4).await.expect("the second copy");
    assert!(second.already_there);
    assert_eq!(
        (
            second.manifests,
            second.blobs,
            second.copied,
            second.bytes_copied
        ),
        (0, 0, 0, 0),
        "nothing is read or written the second time"
    );
}

#[tokio::test]
#[ignore = "needs a registry: TENIR_TEST_REGISTRY"]
async fn blobs_there_already_are_not_copied_again() {
    let registry = registry();
    let client = client(&registry);
    let from = repository(&registry, "from");
    let to = repository(&registry, "to");
    let (digest, _, images) = push_index(&client, &from, "1.0").await;

    // One of the index's images first, alone: its config and two layers.
    let alone = copied(&format!("{from}@{}", images[0]), &to, 1)
        .await
        .expect("one image");
    assert_eq!((alone.manifests, alone.blobs, alone.copied), (1, 3, 3));

    let index = copied(&format!("{from}@{digest}"), &to, 1)
        .await
        .expect("the index");
    assert!(!index.already_there, "the index itself was not there");
    assert_eq!(index.manifests, 3);
    assert_eq!(index.blobs, 5);
    assert_eq!(
        index.copied, 2,
        "only the arm64 image's config and its own layer"
    );
}

#[tokio::test]
#[ignore = "needs a registry: TENIR_TEST_REGISTRY"]
async fn a_docker_image_keeps_its_media_type_and_digest() {
    let registry = registry();
    let client = client(&registry);
    let from = repository(&registry, "from");
    let to = repository(&registry, "to");
    let (digest, manifest, _) = push_image(
        &client,
        &from,
        "amd64",
        &[noise("docker one", 500), noise("docker two", 700)],
        true,
    )
    .await;
    let done = copied(&format!("{from}@{digest}"), &to, 8)
        .await
        .expect("the copy");
    assert_eq!((done.manifests, done.blobs, done.copied), (1, 3, 3));
    assert_eq!(manifest_at(&client, &done.to).await, manifest);
}

#[tokio::test]
#[ignore = "needs a registry: TENIR_TEST_REGISTRY"]
async fn a_tag_is_pinned_to_the_digest_its_manifest_has() {
    let registry = registry();
    let client = client(&registry);
    let from = repository(&registry, "from");
    let (digest, _, _) = push_index(&client, &from, "0.6.2").await;
    let pinned = pin(&format!("{from}:0.6.2"), &CredentialSource::None, &[])
        .await
        .expect("the tag is read");
    assert_eq!(pinned, format!("{from}:0.6.2@{digest}"));
    let given = format!("{from}@{digest}");
    assert_eq!(
        pin(&given, &CredentialSource::None, &[])
            .await
            .expect("pinned"),
        given,
        "an image pinned already is given back as it is"
    );
}

// Tenir's own image goes under its release's tag too: the keeper reads newer
// releases from the version tags of the repository its image comes from.

#[tokio::test]
#[ignore = "needs a registry: TENIR_TEST_REGISTRY"]
async fn the_release_s_tag_goes_beside_the_digest_and_its_releases_are_read_there() {
    let registry = registry();
    let client = client(&registry);
    let from = repository(&registry, "from");
    let to = repository(&registry, "to");
    let (digest, index, _) = push_index(&client, &from, "0.6.2").await;
    let image = format!("{from}:0.6.2@{digest}");

    let first = copied_under(&image, &to, "0.6.2").await.expect("the copy");
    assert!(!first.already_there);
    assert_eq!(first.tagged.as_deref(), Some("0.6.2"));
    assert_eq!(
        manifest_at(&client, &format!("{to}:0.6.2")).await,
        index,
        "the tag names the index that the digest names"
    );
    // As the keeper reads them from inside kind: through the registry's
    // address, over plain HTTP.
    let releases = versions(&to, &CredentialSource::None, Some(&registry))
        .await
        .expect("the releases are read");
    assert_eq!(
        releases,
        [Tagged {
            tag: "0.6.2".into(),
            image: format!("{to}:0.6.2@{digest}"),
        }],
        "the release the copy is of, and nothing newer"
    );

    let second = copied_under(&image, &to, "0.6.2")
        .await
        .expect("the second copy");
    assert!(second.already_there);
    assert_eq!(
        second.tagged, None,
        "the tag names the digest already: nothing is written"
    );
}

#[tokio::test]
#[ignore = "needs a registry: TENIR_TEST_REGISTRY"]
async fn an_image_there_by_its_digest_alone_gets_the_tag_and_no_blob_again() {
    let registry = registry();
    let client = client(&registry);
    let from = repository(&registry, "from");
    let to = repository(&registry, "to");
    let (digest, index, _) = push_index(&client, &from, "0.6.2").await;
    let image = format!("{from}:0.6.2@{digest}");

    // As the copy left a cluster's registry before: by digest alone, the
    // repository has no tags, and the registry does not know it by name.
    let before = copied(&image, &to, 4)
        .await
        .expect("the copy by digest alone");
    assert_eq!(before.tagged, None);
    let refused = versions(&to, &CredentialSource::None, Some(&registry))
        .await
        .expect_err("a repository without tags has no releases to read");
    assert!(refused.contains("tags"), "{refused}");

    let after = copied_under(&image, &to, "0.6.2")
        .await
        .expect("the copy under the tag");
    assert!(after.already_there);
    assert_eq!(
        (
            after.manifests,
            after.blobs,
            after.copied,
            after.bytes_copied
        ),
        (0, 0, 0, 0),
        "no manifest of the image is copied again, nor any blob"
    );
    assert_eq!(after.tagged.as_deref(), Some("0.6.2"));
    assert_eq!(manifest_at(&client, &format!("{to}:0.6.2")).await, index);
    let releases = versions(&to, &CredentialSource::None, Some(&registry))
        .await
        .expect("now the releases are read");
    assert_eq!(
        releases.iter().map(|r| r.tag.as_str()).collect::<Vec<_>>(),
        ["0.6.2"]
    );
}

#[tokio::test]
#[ignore = "needs a registry: TENIR_TEST_REGISTRY"]
async fn a_tag_that_names_another_image_is_moved_to_the_one_copied() {
    let registry = registry();
    let client = client(&registry);
    let earlier = repository(&registry, "earlier");
    let later = repository(&registry, "later");
    let to = repository(&registry, "to");
    let (first, _, _) = push_index(&client, &earlier, "0.6.2").await;
    let (second, index, _) = push_index(&client, &later, "0.6.2").await;
    assert_ne!(first, second);

    copied_under(&format!("{earlier}:0.6.2@{first}"), &to, "0.6.2")
        .await
        .expect("the first build's copy");
    let moved = copied_under(&format!("{later}:0.6.2@{second}"), &to, "0.6.2")
        .await
        .expect("a later build's copy, under the same tag");
    assert_eq!(moved.tagged.as_deref(), Some("0.6.2"));
    assert_eq!(
        manifest_at(&client, &format!("{to}:0.6.2")).await,
        index,
        "the tag names the image copied last"
    );
}
