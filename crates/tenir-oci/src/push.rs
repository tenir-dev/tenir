// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The upload of a blob. A blob goes in one request: a `POST` that opens the
//! upload, then one `PUT` with `digest=` that streams the whole blob, which
//! every registry must take. Google Artifact Registry takes nothing else: it
//! answers 405 to the pieces of an upload in pieces (`POST`, `PATCH`, `PUT`).
//! Nothing here sends a blob in pieces, whatever the registry answers.
//!
//! A blob whose size is not known is read once for its size, then goes in one
//! request, read anew.
//!
//! A connection that drops restarts the blob from its first byte, read anew.
//! The request ends only once all of the blob's bytes are found to be its
//! digest, and its size, so a blob that is not what it should be is never
//! whole at the registry.

use std::convert::Infallible;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::stream::BoxStream;
use futures::{Stream, StreamExt};
use oci_client::errors::{DigestError, OciDistributionError};
use oci_client::{Client, Reference, RegistryOperation};
use sha2::{Digest as _, Sha256};

use crate::copy::chunks;
use crate::registry::CredentialSource;
use crate::wrap::{self, Endpoint, WrapError};

/// How much of a blob one request in one piece holds in memory.
const PIECE: usize = 1024 * 1024;

/// How many times a blob whose connection drops is sent, and the wait
/// between.
const TRIES: u32 = 3;
const WAIT: Duration = Duration::from_secs(1);

/// How long an upload may stand still before it counts as dropped. A whole
/// upload may take as long as it needs.
const STALL: Duration = Duration::from_secs(60);

/// A blob's bytes, as they are read.
pub type Bytes = BoxStream<'static, Result<bytes::Bytes, std::io::Error>>;

/// Why a blob was not pushed. `E` is what opening its bytes gives.
#[derive(Debug)]
pub enum PushError<E> {
    Open(E),
    /// Its bytes stopped coming from where they are read.
    Read(std::io::Error),
    /// Its bytes are this digest, not its own.
    Digest {
        found: String,
    },
    /// Its bytes are more, or fewer, than its size.
    Size {
        size: u64,
    },
    Refused(OciDistributionError),
}

impl PushError<Infallible> {
    /// For bytes in memory, which always open.
    fn into_distribution(self, digest: &str) -> OciDistributionError {
        match self {
            Self::Open(never) => match never {},
            Self::Read(e) => OciDistributionError::IoError(e),
            Self::Digest { found } => DigestError::VerificationError {
                expected: digest.to_owned(),
                actual: found,
            }
            .into(),
            Self::Size { size } => {
                OciDistributionError::GenericError(Some(format!("{digest} is not {size} bytes")))
            }
            Self::Refused(e) => e,
        }
    }
}

/// What was wrong with a blob's bytes, kept where the upload's own error
/// does not hide it.
enum Bad {
    Read(std::io::Error),
    Digest(String),
    Size(u64),
}

type Slot = Arc<Mutex<Option<Bad>>>;

/// Pushes blobs to one repository.
pub struct Pusher {
    /// Sends a blob in one request, however long it takes.
    whole: Client,
    at: Reference,
    stall: Duration,
}

impl Pusher {
    /// For `name`'s repository, at its endpoint when there is one.
    pub async fn open(
        name: &Reference,
        credentials: &CredentialSource,
        endpoints: &[Endpoint],
    ) -> Result<Self, OpenError> {
        let (whole, auth, at) = wrap::upload_client(name, credentials, endpoints)?;
        whole
            .auth(&at, &auth, RegistryOperation::Push)
            .await
            .map_err(OpenError::Refused)?;
        Ok(Self {
            whole,
            at,
            stall: STALL,
        })
    }

    /// Pushes bytes held in memory.
    pub async fn bytes(
        &self,
        digest: &str,
        bytes: impl Into<bytes::Bytes>,
    ) -> Result<(), OciDistributionError> {
        let bytes: bytes::Bytes = bytes.into();
        let size = bytes.len();
        let open = || async {
            let bytes = bytes.clone();
            let parts = (0..size)
                .step_by(PIECE)
                .map(move |at| Ok(bytes.slice(at..size.min(at + PIECE))));
            Ok::<_, Infallible>(futures::stream::iter(parts).boxed())
        };
        self.blob(digest, Some(size as u64), open)
            .await
            .map_err(|e| e.into_distribution(digest))
    }

    /// Pushes the blob `digest`, of `size` bytes when that is known, from
    /// the bytes `open` gives, which are its first again each time.
    pub async fn blob<E, F, R>(
        &self,
        digest: &str,
        size: Option<u64>,
        open: F,
    ) -> Result<(), PushError<E>>
    where
        F: Fn() -> R,
        R: Future<Output = Result<Bytes, E>>,
    {
        let size = match size {
            Some(size) => size,
            None => drained(&open, digest, None).await?,
        };
        self.in_one_request(digest, size, &open).await
    }

    async fn in_one_request<E, F, R>(
        &self,
        digest: &str,
        size: u64,
        open: &F,
    ) -> Result<(), PushError<E>>
    where
        F: Fn() -> R,
        R: Future<Output = Result<Bytes, E>>,
    {
        if size == 0 {
            // A request without a body never reads one, so it is read here.
            drained(open, digest, Some(0)).await?;
        }
        let mut tries = 1;
        loop {
            let slot = Slot::default();
            let moved = Arc::new(AtomicU64::new(0));
            let stream = open().await.map_err(PushError::Open)?;
            let stream = checked(stream, digest, Some(size), &slot, &moved);
            let counted = Arc::clone(&moved);
            let pieces = chunks(stream, PIECE).inspect(move |_| {
                counted.fetch_add(1, Ordering::Relaxed);
            });
            let sent = tokio::select! {
                sent = self.whole.push_blob_stream(&self.at, pieces, digest, Some(size)) => sent,
                () = stalled(&moved, self.stall) => Err(OciDistributionError::IoError(
                    std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        format!("the upload stood still for {} seconds", self.stall.as_secs()),
                    ),
                )),
            };
            match outcome(sent.map(|_| ()), &slot) {
                Err(PushError::Read(_)) if tries < TRIES => {}
                Err(PushError::Refused(error)) if dropped(&error) && tries < TRIES => {}
                done => return done,
            }
            tries += 1;
            tokio::time::sleep(WAIT).await;
        }
    }
}

#[derive(Debug)]
pub enum OpenError {
    Reference(WrapError),
    Refused(OciDistributionError),
}

impl From<WrapError> for OpenError {
    fn from(error: WrapError) -> Self {
        Self::Reference(error)
    }
}

/// Whether the digest is one whose bytes are checked here.
fn checkable(digest: &str) -> bool {
    digest.starts_with("sha256:")
}

/// Whether the connection went, rather than the registry answered.
fn dropped(error: &OciDistributionError) -> bool {
    matches!(
        error,
        OciDistributionError::RequestError(_) | OciDistributionError::IoError(_)
    )
}

/// How an upload ended. What was wrong with the blob's bytes comes before
/// what the upload made of it.
fn outcome<E>(sent: Result<(), OciDistributionError>, slot: &Slot) -> Result<(), PushError<E>> {
    let bad = slot.lock().ok().and_then(|mut bad| bad.take());
    match bad {
        Some(bad) => Err(told(bad)),
        None => sent.map_err(PushError::Refused),
    }
}

fn told<E>(bad: Bad) -> PushError<E> {
    match bad {
        Bad::Read(e) => PushError::Read(e),
        Bad::Digest(found) => PushError::Digest { found },
        Bad::Size(size) => PushError::Size { size },
    }
}

/// Ends once `moved` has not changed for `stall`.
async fn stalled(moved: &AtomicU64, stall: Duration) {
    loop {
        let before = moved.load(Ordering::Relaxed);
        tokio::time::sleep(stall).await;
        if moved.load(Ordering::Relaxed) == before {
            return;
        }
    }
}

/// Reads a blob to its end, checked, and gives its size.
async fn drained<E, F, R>(open: &F, digest: &str, size: Option<u64>) -> Result<u64, PushError<E>>
where
    F: Fn() -> R,
    R: Future<Output = Result<Bytes, E>>,
{
    let slot = Slot::default();
    let stream = open().await.map_err(PushError::Open)?;
    let mut stream = checked(stream, digest, size, &slot, &Arc::default());
    let mut read = 0;
    while let Some(Ok(bytes)) = stream.next().await {
        read += bytes.len() as u64;
    }
    outcome(Ok(()), &slot).map(|()| read)
}

/// `stream`, which ends with an error when its bytes are not `digest` or
/// not `size` bytes; why goes in `slot`. `moved` counts what comes.
fn checked(
    stream: Bytes,
    digest: &str,
    size: Option<u64>,
    slot: &Slot,
    moved: &Arc<AtomicU64>,
) -> impl Stream<Item = Result<bytes::Bytes, std::io::Error>> + Send + Unpin + 'static {
    let digest = digest.to_owned();
    let slot = Arc::clone(slot);
    let moved = Arc::clone(moved);
    let bad = move |bad: Bad| {
        let error = std::io::Error::other("the blob's bytes are not the blob");
        if let Ok(mut slot) = slot.lock() {
            *slot = Some(bad);
        }
        Some((Err(error), None))
    };
    Box::pin(futures::stream::unfold(
        Some((stream, Sha256::new(), 0u64)),
        move |state| {
            let (bad, digest, moved) = (bad.clone(), digest.clone(), Arc::clone(&moved));
            async move {
                let (mut stream, mut hasher, mut read) = state?;
                match stream.next().await {
                    Some(Ok(bytes)) => {
                        moved.fetch_add(1, Ordering::Relaxed);
                        hasher.update(&bytes);
                        read += bytes.len() as u64;
                        match size {
                            Some(size) if read > size => bad(Bad::Size(size)),
                            _ => Some((Ok(bytes), Some((stream, hasher, read)))),
                        }
                    }
                    // A registry's bytes are checked as they are read, too.
                    Some(Err(error)) => bad(
                        match error
                            .get_ref()
                            .and_then(|e| e.downcast_ref::<DigestError>())
                        {
                            Some(DigestError::VerificationError { actual, .. }) => {
                                Bad::Digest(actual.clone())
                            }
                            _ => Bad::Read(error),
                        },
                    ),
                    None => {
                        let hex: String = hasher
                            .finalize()
                            .iter()
                            .map(|b| format!("{b:02x}"))
                            .collect();
                        let found = format!("sha256:{hex}");
                        if checkable(&digest) && found != digest {
                            return bad(Bad::Digest(found));
                        }
                        match size {
                            Some(size) if read != size => bad(Bad::Size(size)),
                            _ => None,
                        }
                    }
                }
            }
        },
    ))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::*;
    use crate::registry;

    /// A registry that opens uploads, then takes one `PUT` and answers it
    /// once the body is whole, or never when `mute`. Counts its `PUT`s.
    async fn registry(mute: bool) -> (Pusher, Arc<AtomicUsize>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a port");
        let host = format!(
            "localhost:{}",
            listener.local_addr().expect("address").port()
        );
        let puts = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&puts);
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let counted = Arc::clone(&counted);
                tokio::spawn(async move {
                    let mut seen = Vec::new();
                    loop {
                        let head = loop {
                            if let Some(end) = seen.windows(4).position(|w| w == b"\r\n\r\n") {
                                let head =
                                    String::from_utf8_lossy(&seen[..end]).to_ascii_lowercase();
                                seen.drain(..end + 4);
                                break head;
                            }
                            if socket.read_buf(&mut seen).await.unwrap_or(0) == 0 {
                                return;
                            }
                        };
                        let length: usize = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length: "))
                            .and_then(|l| l.parse().ok())
                            .unwrap_or(0);
                        while seen.len() < length {
                            if socket.read_buf(&mut seen).await.unwrap_or(0) == 0 {
                                return;
                            }
                        }
                        seen.drain(..length);
                        let answer = if head.starts_with("put") {
                            counted.fetch_add(1, Ordering::Relaxed);
                            if mute {
                                std::future::pending::<()>().await;
                            }
                            "201 Created\r\nLocation: /v2/x/blobs/y"
                        } else {
                            "202 Accepted\r\nLocation: /up/1"
                        };
                        let answer = format!("HTTP/1.1 {answer}\r\nContent-Length: 0\r\n\r\n");
                        if socket.write_all(answer.as_bytes()).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        let pusher = Pusher {
            whole: registry::upload_client(&host, true),
            at: format!("{host}/acme/app:1").parse().expect("a reference"),
            stall: Duration::from_millis(400),
        };
        (pusher, puts)
    }

    #[tokio::test]
    async fn a_slow_upload_that_moves_is_not_ended() {
        let (pusher, puts) = registry(false).await;
        let digest = wrap::sha256(&[7u8; 100]);
        let done = pusher
            .blob(&digest, Some(100), || async {
                let slow = futures::stream::iter(0..10).then(|_| async {
                    tokio::time::sleep(Duration::from_millis(120)).await;
                    Ok(bytes::Bytes::from_static(&[7; 10]))
                });
                Ok::<_, Infallible>(slow.boxed())
            })
            .await;
        assert!(done.is_ok(), "{done:?}");
        assert_eq!(puts.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn an_upload_that_stands_still_is_sent_again_and_given_up() {
        let (pusher, puts) = registry(true).await;
        let bytes = b"a blob".to_vec();
        let open = || async {
            let one = futures::stream::iter([Ok(bytes::Bytes::from_static(b"a blob"))]);
            Ok::<_, Infallible>(one.boxed())
        };
        let done = pusher
            .in_one_request(&wrap::sha256(&bytes), 6, &open)
            .await
            .expect_err("no answer");
        assert!(
            matches!(&done, PushError::Refused(OciDistributionError::IoError(e))
                if e.kind() == std::io::ErrorKind::TimedOut),
            "{done:?}"
        );
        assert_eq!(puts.load(Ordering::Relaxed), TRIES as usize);
    }
}
