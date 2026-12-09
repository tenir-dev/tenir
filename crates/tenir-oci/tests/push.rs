// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The upload of a blob, to a registry in this process that takes uploads as
//! Google Artifact Registry does: a `POST`, then one `PUT` with the whole blob,
//! and 405 to a `PATCH`. A blob sent in pieces fails these tests.

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures::StreamExt as _;
use oci_client::client::{ClientConfig, ClientProtocol};
use oci_client::errors::OciDistributionError;
use oci_client::secrets::RegistryAuth;
use oci_client::{Client, Reference, RegistryOperation};
use support::{ANYTHING, Served, Takes, sha256};
use tenir_oci::copy::CHUNK;
use tenir_oci::push::{PushError, Pusher};
use tenir_oci::registry::{Access, Probe, probe};
use tenir_oci::{CopyError, CredentialSource, ImageCopy, copy};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

const MEG: usize = 1024 * 1024;

fn blob(size: usize) -> Vec<u8> {
    (0..size).map(|i| (i % 251) as u8).collect()
}

async fn pusher(host: &str) -> Pusher {
    // rustls 0.23.48 deprecates ring for its lack of post-quantum key exchange; Tenir keeps ring.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = Client::new(ClientConfig {
        protocol: ClientProtocol::HttpsExcept(vec![host.to_owned()]),
        ..ClientConfig::default()
    });
    let name: Reference = format!("{host}/acme/app:1").parse().expect("a name");
    client
        .auth(&name, &RegistryAuth::Anonymous, RegistryOperation::Push)
        .await
        .expect("signed in");
    Pusher::open(&name, &CredentialSource::None, &[])
        .await
        .expect("a pusher")
}

/// How a push ended, and how often its bytes were opened.
type Pushed = (Result<(), PushError<String>>, usize);

/// Pushes `bytes` as `digest`. The first `broken` times, their stream ends
/// in an error halfway.
async fn push(
    pusher: &Pusher,
    digest: &str,
    size: Option<u64>,
    bytes: &[u8],
    broken: usize,
) -> Pushed {
    let opened = AtomicUsize::new(0);
    let done = pusher
        .blob(digest, size, || async {
            let mut parts: Vec<Result<bytes::Bytes, std::io::Error>> = bytes
                .chunks(64 * 1024)
                .map(|part| Ok(bytes::Bytes::copy_from_slice(part)))
                .collect();
            if opened.fetch_add(1, Ordering::Relaxed) < broken {
                parts.truncate(parts.len() / 2);
                parts.push(Err(std::io::Error::other("the source went away")));
            }
            Ok(futures::stream::iter(parts).boxed())
        })
        .await;
    (done, opened.into_inner())
}

/// Pushes `bytes` whole, as they are.
async fn whole(served: &Served, size: Option<u64>, bytes: &[u8]) -> (Pusher, Pushed) {
    let pusher = pusher(&served.host()).await;
    let done = push(&pusher, &sha256(bytes), size, bytes, 0).await;
    (pusher, done)
}

/// The methods of the requests that write.
async fn methods(served: &Served) -> Vec<String> {
    served
        .writes()
        .await
        .iter()
        .map(|w| w.split(' ').next().expect("a method").to_owned())
        .collect()
}

fn refused(done: &Pushed) -> Option<u16> {
    match &done.0 {
        Err(PushError::Refused(OciDistributionError::ServerError { code, .. })) => Some(*code),
        _ => None,
    }
}

#[tokio::test]
async fn a_blob_goes_in_one_request_whatever_its_size() {
    {
        for size in [0, 1, CHUNK, 3 * CHUNK + 7] {
            let served = Served::taking(ANYTHING).await;
            let bytes = blob(size);
            let (_, done) = whole(&served, Some(size as u64), &bytes).await;
            assert!(done.0.is_ok(), "{size}: {done:?}");
            assert_eq!(done.1, if size == 0 { 2 } else { 1 });
            assert_eq!(served.holds().blobs[&sha256(&bytes)], bytes);
            assert_eq!(methods(&served).await, ["POST", "PUT"], "{size}");
        }
    }
}

#[tokio::test]
async fn bytes_in_memory_go_in_one_request_too() {
    let served = Served::taking(ANYTHING).await;
    let pusher = pusher(&served.host()).await;
    for size in [0, 2 * CHUNK + 1] {
        let bytes = blob(size);
        let digest = sha256(&bytes);
        pusher.bytes(&digest, bytes.clone()).await.expect("pushed");
        assert_eq!(served.holds().blobs[&digest], bytes);
    }
    let error = pusher
        .bytes(&sha256(b"another"), blob(10))
        .await
        .expect_err("not its digest");
    assert!(
        matches!(error, OciDistributionError::DigestError(_)),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_blob_of_no_known_size_is_read_for_its_size_then_sent_in_one_request() {
    let bytes = blob(2 * CHUNK + 7);
    let served = Served::taking(ANYTHING).await;
    let (_, done) = whole(&served, None, &bytes).await;
    assert!(done.0.is_ok() && done.1 == 2, "{done:?}");
    assert_eq!(served.holds().blobs[&sha256(&bytes)], bytes);
    assert_eq!(methods(&served).await, ["POST", "PUT"]);
    let served = Served::taking(ANYTHING).await;
    let (_, done) = whole(&served, None, &[]).await;
    assert!(done.0.is_ok(), "{done:?}");
    assert!(served.holds().blobs[&sha256(&[])].is_empty());
}

#[tokio::test]
async fn a_registry_that_refuses_a_large_request_is_not_sent_pieces() {
    let served = Served::taking(Takes {
        most: CHUNK,
        ..ANYTHING
    })
    .await;
    let bytes = blob(2 * CHUNK);
    let (_, done) = whole(&served, Some(bytes.len() as u64), &bytes).await;
    assert_eq!(refused(&done), Some(413), "{done:?}");
    assert_eq!(methods(&served).await, ["POST", "PUT"]);
}

#[tokio::test]
async fn bytes_that_are_not_the_blob_are_never_whole_at_the_registry() {
    for size in [100, 2 * CHUNK] {
        let served = Served::open().await;
        let pusher = pusher(&served.host()).await;
        let bytes = blob(size);
        let mut other = bytes.clone();
        other[size - 1] ^= 1;
        let digest = sha256(&bytes);
        for known in [Some(size as u64), None] {
            let (done, opened) = push(&pusher, &digest, known, &other, 0).await;
            assert!(
                matches!(&done, Err(PushError::Digest { found }) if *found == sha256(&other)),
                "{done:?}"
            );
            assert_eq!(opened, 1, "not sent again");
        }
        for wrong in [size as u64 - 1, size as u64 + 1, 0] {
            let (done, _) = push(&pusher, &digest, Some(wrong), &bytes, 0).await;
            assert!(
                matches!(done, Err(PushError::Size { size }) if size == wrong),
                "{done:?}"
            );
        }
        assert!(served.holds().blobs.is_empty());
        let methods = methods(&served).await;
        assert!(!methods.iter().any(|m| m == "PUT"), "{methods:?}");
    }
}

#[tokio::test]
async fn a_blob_spoiled_on_its_way_is_refused_once() {
    let served = Served::taking(Takes {
        spoils: true,
        ..ANYTHING
    })
    .await;
    let (_, done) = whole(&served, Some(100), &blob(100)).await;
    assert_eq!(refused(&done), Some(400), "{done:?}");
    assert_eq!(methods(&served).await, ["POST", "PUT"]);
    assert!(served.holds().blobs.is_empty());
}

/// A proxy to `to` that closes the connection of a request whose body is
/// over `most` bytes, part of it sent, the first `times` times. Gives its
/// host and how many it closed.
async fn dropping(to: String, most: usize, times: usize) -> (String, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port");
    let host = format!(
        "localhost:{}",
        listener.local_addr().expect("address").port()
    );
    let dropped = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&dropped);
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            let (to, count) = (to.clone(), Arc::clone(&count));
            tokio::spawn(async move {
                let server = tokio::net::TcpStream::connect(to).await.expect("server");
                let (mut client_in, mut client_out) = client.into_split();
                let (mut server_in, mut server_out) = server.into_split();
                let back = tokio::spawn(async move {
                    let _ = tokio::io::copy(&mut server_in, &mut client_out).await;
                });
                let mut buffer = vec![0; 64 * 1024];
                let mut left: Option<usize> = None;
                while let Ok(n @ 1..) = client_in.read(&mut buffer).await {
                    let text = String::from_utf8_lossy(&buffer[..n]).to_ascii_lowercase();
                    let length = text
                        .split_once("content-length: ")
                        .and_then(|(_, rest)| rest.split("\r\n").next()?.parse::<usize>().ok());
                    if length.is_some_and(|l| l > most) && count.load(Ordering::Relaxed) < times {
                        left = Some(most);
                    }
                    if server_out.write_all(&buffer[..n]).await.is_err() {
                        break;
                    }
                    if let Some(some) = &mut left {
                        *some = some.saturating_sub(n);
                        if *some == 0 {
                            count.fetch_add(1, Ordering::Relaxed);
                            break;
                        }
                    }
                }
                back.abort();
            });
        }
    });
    (host, dropped)
}

#[tokio::test]
async fn a_dropped_connection_sends_the_blob_whole_again() {
    let served = Served::taking(ANYTHING).await;
    let (host, dropped) = dropping(
        format!("127.0.0.1:{}", served.server.address().port()),
        MEG,
        2,
    )
    .await;
    let bytes = blob(2 * CHUNK + 3);
    let pusher = pusher(&host).await;
    let (done, opened) = push(
        &pusher,
        &sha256(&bytes),
        Some(bytes.len() as u64),
        &bytes,
        0,
    )
    .await;
    assert!(done.is_ok(), "{done:?}");
    assert_eq!((opened, dropped.load(Ordering::Relaxed)), (3, 2));
    assert_eq!(served.holds().blobs[&sha256(&bytes)], bytes);
}

#[tokio::test]
async fn a_connection_that_drops_every_large_request_ends_in_an_error_not_in_pieces() {
    let served = Served::taking(ANYTHING).await;
    let (host, dropped) = dropping(
        format!("127.0.0.1:{}", served.server.address().port()),
        CHUNK,
        usize::MAX,
    )
    .await;
    let bytes = blob(3 * CHUNK);
    let pusher = pusher(&host).await;
    let (done, opened) = push(
        &pusher,
        &sha256(&bytes),
        Some(bytes.len() as u64),
        &bytes,
        0,
    )
    .await;
    assert!(matches!(&done, Err(PushError::Refused(_))), "{done:?}");
    assert_eq!((opened, dropped.load(Ordering::Relaxed)), (3, 3));
    assert!(served.holds().blobs.is_empty());
    assert!(!methods(&served).await.iter().any(|m| m == "PATCH"));
}

#[tokio::test]
async fn bytes_that_stop_coming_are_read_again_from_the_first() {
    let served = Served::taking(ANYTHING).await;
    let bytes = blob(2 * CHUNK + 3);
    let pusher = pusher(&served.host()).await;
    let size = Some(bytes.len() as u64);
    let (done, opened) = push(&pusher, &sha256(&bytes), size, &bytes, 1).await;
    assert!(done.is_ok() && opened == 2, "{done:?}");
    assert_eq!(served.holds().blobs[&sha256(&bytes)], bytes);
    let other = blob(CHUNK);
    let size = Some(other.len() as u64);
    let (done, opened) = push(&pusher, &sha256(&other), size, &other, 9).await;
    assert!(
        matches!(&done, Err(PushError::Read(e)) if e.to_string().contains("went away")),
        "{done:?}"
    );
    assert_eq!(opened, 3);
}

/// An image of one large layer in a registry of its own, and its name there.
async fn image(layer: &[u8]) -> (Served, String) {
    let from = Served::open().await;
    let manifest = {
        let mut holds = from.holds();
        let config = holds.put_blob(b"{}");
        let digest = holds.put_blob(layer);
        let manifest = serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 2,
            "config": { "digest": config, "size": 2 },
            "layers": [{ "digest": digest, "size": layer.len() }],
        }))
        .expect("JSON");
        holds.put_manifest(
            "acme/app",
            "application/vnd.oci.image.manifest.v1+json",
            &manifest,
        )
    };
    let name = format!("{}/acme/app@{manifest}", from.host());
    (from, name)
}

async fn copied(image: &str, to: &Served) -> Result<tenir_oci::Copied, CopyError> {
    copy(&ImageCopy {
        image,
        to: &format!("{}/copy/app", to.host()),
        tag: None,
        credentials: &CredentialSource::None,
        endpoints: &[],
        jobs: 4,
    })
    .await
}

#[tokio::test]
async fn an_image_is_copied_to_a_registry_that_takes_one_request_a_blob() {
    let layer = blob(2 * CHUNK + 11);
    let (_from, name) = image(&layer).await;
    let to = Served::taking(ANYTHING).await;
    let done = copied(&name, &to).await.expect("copied");
    assert_eq!((done.copied, done.manifests), (2, 1));
    assert_eq!(to.holds().blobs[&sha256(&layer)], layer);
    let writes = methods(&to).await;
    assert!(!writes.iter().any(|m| m == "PATCH"), "{writes:?}");
}

#[tokio::test]
async fn a_layer_that_is_not_its_digest_is_refused_before_it_is_whole() {
    let layer = blob(CHUNK + 11);
    let (from, name) = image(&layer).await;
    let mut other = layer.clone();
    other[CHUNK + 10] ^= 1;
    let digest = sha256(&layer);
    from.holds().blobs.insert(digest.clone(), other.clone());
    let to = Served::taking(ANYTHING).await;
    let error = copied(&name, &to).await.expect_err("refused");
    assert!(
        matches!(&error, CopyError::Digest { wanted, found, .. }
            if *wanted == digest && *found == sha256(&other)),
        "{error}"
    );
    assert!(!to.holds().blobs.contains_key(&sha256(&other)));
}

#[tokio::test]
async fn the_probe_pushes_to_a_registry_that_takes_one_request_a_blob() {
    let served = Served::taking(ANYTHING).await;
    let report = probe(&Probe {
        repository: format!("{}/acme", served.host()),
        image: None,
        push: true,
        credentials: CredentialSource::None,
    })
    .await
    .expect("probed");
    assert!(
        matches!(report.push, Some(Access::Allowed { .. })),
        "{report:?}"
    );
}
