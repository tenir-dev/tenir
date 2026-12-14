// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The TLS of the driver's port: the pod's own certificate,
//! and one client, the door.
//!
//! - **The server's certificate** is the credential bundle that the kubelet
//!   writes for the pod from the `servicedns` signer, for the Service's name
//!   `session-driver.tenir-runs-<team>.svc`, which the door verifies exactly:
//!   one PEM file with the private key and the certificate chain. The kubelet
//!   rotates it, so the file is read again every [`RELOAD_EVERY`] and a new
//!   content is used from the next connection on.
//! - **The client** must present a certificate that the trust bundle of the
//!   signer of the door's own certificate verifies, the `podidentity`
//!   signer's (`packs/door/templates/door.yaml`, the door's `client`
//!   volume), with the door's identity, `spiffe://cluster.local/ns/tenir-door/sa/door`,
//!   as a URI name. Any other client fails the handshake: no certificate, one
//!   another CA issued, or one of this CA for another identity. The bundle is
//!   read again with the certificate.
//!
//! The server offers HTTP/2 alone (ALPN `h2`): gRPC is all it serves.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use rustls::client::danger::HandshakeSignatureValid;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, UnixTime};
use rustls::server::WebPkiClientVerifier;
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{
    DigitallySignedStruct, DistinguishedName, RootCertStore, ServerConfig, SignatureScheme,
};

/// How often the certificate and the trust bundle are read again.
pub const RELOAD_EVERY: Duration = Duration::from_secs(10);

/// The door's identity: the URI name of its pod certificate, for the door's
/// service account `door` in its namespace `tenir-door`, as Tenir renders
/// the door and the driver's `--door-identity`.
pub const DOOR_IDENTITY: &str = "spiffe://cluster.local/ns/tenir-door/sa/door";

/// The files the server's TLS is made from, and who may call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsFiles {
    /// The pod's credential bundle: a private key and a certificate chain,
    /// PEM, in one file.
    pub bundle: PathBuf,
    /// The trust bundle the door's client certificate is verified against.
    pub client_ca: PathBuf,
    /// The one identity admitted: a URI name of the client's certificate.
    pub client_identity: String,
}

/// Why the server's TLS could not be made from the files.
#[derive(Debug)]
pub struct TlsError(String);

impl fmt::Display for TlsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TlsError {}

fn read(path: &Path, what: &str) -> Result<Vec<u8>, TlsError> {
    std::fs::read(path).map_err(|e| TlsError(format!("{what} {}: {e}", path.display())))
}

impl TlsFiles {
    /// The files' bytes, as they are now.
    fn contents(&self) -> Result<(Vec<u8>, Vec<u8>), TlsError> {
        Ok((
            read(&self.bundle, "the credential bundle")?,
            read(&self.client_ca, "the door's trust bundle")?,
        ))
    }

    /// The server's configuration from `bundle` and `ca`, the files' bytes.
    fn config(&self, bundle: &[u8], ca: &[u8]) -> Result<Arc<ServerConfig>, TlsError> {
        let provider = provider();
        let chain: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(bundle)
            .collect::<Result<_, _>>()
            .map_err(|e| {
                TlsError(format!(
                    "the credential bundle {}: {e}",
                    self.bundle.display()
                ))
            })?;
        if chain.is_empty() {
            return Err(TlsError(format!(
                "the credential bundle {} holds no certificate",
                self.bundle.display()
            )));
        }
        let key = PrivateKeyDer::from_pem_slice(bundle).map_err(|e| {
            TlsError(format!(
                "the credential bundle {} holds no private key: {e}",
                self.bundle.display()
            ))
        })?;
        let mut roots = RootCertStore::empty();
        for cert in CertificateDer::pem_slice_iter(ca) {
            let cert = cert.map_err(|e| {
                TlsError(format!(
                    "the door's trust bundle {}: {e}",
                    self.client_ca.display()
                ))
            })?;
            roots.add(cert).map_err(|e| {
                TlsError(format!(
                    "the door's trust bundle {}: {e}",
                    self.client_ca.display()
                ))
            })?;
        }
        if roots.is_empty() {
            return Err(TlsError(format!(
                "the door's trust bundle {} holds no certificate",
                self.client_ca.display()
            )));
        }
        let inner = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone())
            .build()
            .map_err(|e| TlsError(format!("the door's trust bundle: {e}")))?;
        let verifier = Arc::new(DoorOnly {
            inner,
            identity: self.client_identity.clone(),
        });
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| TlsError(e.to_string()))?
            .with_client_cert_verifier(verifier)
            .with_single_cert(chain, key)
            .map_err(|e| {
                TlsError(format!(
                    "the credential bundle {}: {e}",
                    self.bundle.display()
                ))
            })?;
        config.alpn_protocols = vec![b"h2".to_vec()];
        Ok(Arc::new(config))
    }
}

/// A configuration in use, and the bytes of the bundle and the trust
/// bundle it was made from.
type Current = (Arc<ServerConfig>, Vec<u8>, Vec<u8>);

/// The server's TLS, read again from its files as they change.
pub struct Tls {
    files: TlsFiles,
    /// The configuration in use and the bytes it was made from.
    current: RwLock<Option<Current>>,
}

impl Tls {
    pub fn new(files: TlsFiles) -> Self {
        Self {
            files,
            current: RwLock::new(None),
        }
    }

    /// The configuration for the next connection: `None` until the files
    /// could be read once.
    pub fn config(&self) -> Option<Arc<ServerConfig>> {
        self.current
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|(c, _, _)| c.clone())
    }

    /// Reads the files again. Their content changed: the next connections
    /// use it (`Ok(true)`). A failure keeps what was in use, if anything.
    pub fn reload(&self) -> Result<bool, TlsError> {
        let (bundle, ca) = self.files.contents()?;
        if let Some((_, b, c)) = self
            .current
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            && *b == bundle
            && *c == ca
        {
            return Ok(false);
        }
        let config = self.files.config(&bundle, &ca)?;
        *self.current.write().unwrap_or_else(|e| e.into_inner()) = Some((config, bundle, ca));
        Ok(true)
    }

    pub fn files(&self) -> &TlsFiles {
        &self.files
    }
}

/// A client verifier that admits one identity: the inner verifier's checks
/// of the chain, and then a URI name of the end certificate equal to
/// `identity`.
#[derive(Debug)]
struct DoorOnly {
    inner: Arc<dyn ClientCertVerifier>,
    identity: String,
}

/// The URI names of a certificate.
pub fn uri_names(cert: &CertificateDer<'_>) -> Result<Vec<String>, String> {
    use x509_parser::extensions::GeneralName;
    let (_, parsed) =
        x509_parser::parse_x509_certificate(cert.as_ref()).map_err(|e| e.to_string())?;
    let names = parsed
        .subject_alternative_name()
        .map_err(|e| e.to_string())?
        .map(|san| {
            san.value
                .general_names
                .iter()
                .filter_map(|n| match n {
                    GeneralName::URI(uri) => Some((*uri).to_owned()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(names)
}

impl ClientCertVerifier for DoorOnly {
    fn offer_client_auth(&self) -> bool {
        true
    }

    fn client_auth_mandatory(&self) -> bool {
        true
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        self.inner.root_hint_subjects()
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        let verified = self
            .inner
            .verify_client_cert(end_entity, intermediates, now)?;
        let names = uri_names(end_entity).map_err(|e| {
            rustls::Error::General(format!("the client's certificate cannot be read: {e}"))
        })?;
        if names.contains(&self.identity) {
            Ok(verified)
        } else {
            Err(rustls::Error::General(format!(
                "the client's certificate names {names:?}, and the driver admits {} alone",
                self.identity
            )))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// The crypto provider the server uses, and a client in the tests.
pub fn provider() -> Arc<CryptoProvider> {
    // rustls 0.23.48 deprecates ring for its lack of post-quantum key
    // exchange; Tenir keeps ring.
    #[allow(deprecated)]
    Arc::new(rustls::crypto::ring::default_provider())
}
