// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Agent Substrate's API and its issuer, reached from the machine that runs
//! the suite, as the keeper's pod reaches them in a cluster: with the
//! keeper's own service account token for the API's audience, and with
//! Substrate's `servicedns` trust bundle as the only root. The cluster's
//! service names do not resolve outside it, so each goes through a
//! port-forward, and TLS still checks the name the certificate carries.
//!
//! The token and the bundle are files under the suite's work directory,
//! never under a directory of traces that a run keeps.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, ensure};
use serde_json::Value;
use tenir_substrate::control::{Config, Limits, Retry, Tls};

use crate::cluster::{Cluster, PortForward};

/// Agent Substrate's namespace, as the agent-substrate pack installs it.
pub const NAMESPACE: &str = "ate-system";
/// The name the API's certificate carries, and the audience of its tokens.
pub const API_HOST: &str = "api.ate-system.svc";
/// The signer whose trust bundle verifies the API, the issuer and the door.
pub const SERVICEDNS_SIGNER: &str = "servicedns.podcert.ate.dev/identity";

/// How long a token minted for the API is used before another is minted: it
/// lasts an hour.
const TOKEN_KEPT: Duration = Duration::from_secs(20 * 60);

/// The API's port-forward and the keeper's token, made when first asked for:
/// neither exists before Agent Substrate is installed.
#[derive(Default)]
pub struct Api {
    forward: Mutex<Option<PortForward>>,
    minted: Mutex<Option<Instant>>,
    /// The account whose token the client sends, by namespace and name:
    /// the keeper's when none is given.
    account: Option<(String, String)>,
}

fn private_dir(cluster: &Cluster) -> anyhow::Result<PathBuf> {
    let dir = cluster.work.join("substrate-access");
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(dir)
}

/// Substrate's `servicedns` trust bundle, as the live ClusterTrustBundles
/// hold it, written to a file of the suite's work directory.
pub fn servicedns_bundle(cluster: &Cluster) -> anyhow::Result<PathBuf> {
    let list: Value = serde_json::from_str(&cluster.kubectl(&[
        "get",
        "clustertrustbundles",
        "-l",
        "podcert.ate.dev/canarying=live",
        "-o",
        "json",
    ])?)?;
    let pem: String = list["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|b| b["spec"]["signerName"] == SERVICEDNS_SIGNER)
        .filter_map(|b| b["spec"]["trustBundle"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    ensure!(
        pem.contains("BEGIN CERTIFICATE"),
        "no live trust bundle of {SERVICEDNS_SIGNER} yet"
    );
    let file = private_dir(cluster)?.join("servicedns-ca.pem");
    std::fs::write(&file, pem)?;
    Ok(file)
}

impl Api {
    /// A client that sends a token of the account `name` in `namespace`
    /// rather than the keeper's: for a scenario that reads Agent Substrate
    /// once the keeper's account is gone.
    pub fn as_account(namespace: &str, name: &str) -> Self {
        Self {
            account: Some((namespace.to_owned(), name.to_owned())),
            ..Self::default()
        }
    }

    /// The client's settings, as the keeper's pod has them, but for the
    /// address: the API through a port-forward.
    pub fn config(&self, cluster: &Cluster) -> anyhow::Result<Config> {
        let dir = private_dir(cluster)?;
        let (namespace, account) = self
            .account
            .clone()
            .unwrap_or_else(|| ("tenir-system".to_owned(), "tenir-keeper".to_owned()));
        let token = if self.account.is_none() {
            dir.join("keeper-token")
        } else {
            dir.join(format!("token-{namespace}-{account}"))
        };
        {
            let mut minted = self
                .minted
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if minted.is_none_or(|at| at.elapsed() > TOKEN_KEPT) || !token.exists() {
                let value = cluster
                    .kubectl(&[
                        "-n",
                        &namespace,
                        "create",
                        "token",
                        &account,
                        "--audience",
                        API_HOST,
                        "--duration",
                        "3600s",
                    ])
                    .with_context(|| {
                        format!(
                            "a token of the account {namespace}/{account} for Agent Substrate's API"
                        )
                    })?;
                write_private(&token, value.trim().as_bytes())?;
                *minted = Some(Instant::now());
            }
        }
        let ca_file = servicedns_bundle(cluster)?;
        let port = {
            let mut forward = self
                .forward
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if forward.is_none() {
                *forward = Some(cluster.port_forward(NAMESPACE, "svc/api", 443)?);
            }
            forward.as_ref().map(|f| f.port).unwrap_or_default()
        };
        Ok(Config {
            uri: format!("https://127.0.0.1:{port}"),
            tls: Some(Tls {
                ca_file,
                server_name: API_HOST.into(),
            }),
            token_file: Some(token),
            limits: Limits::default(),
            retry: Retry::default(),
        })
    }

    /// Where the client reaches the API: the local end of its port-forward,
    /// once [`Api::config`] has made it. The port-forward lives as long as
    /// this `Api`: a client used after its `Api` is dropped finds nothing
    /// listening there.
    pub fn address(&self) -> String {
        self.forward
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map_or_else(
                || "no port-forward made yet".to_owned(),
                |f| {
                    format!(
                        "https://127.0.0.1:{}, a port-forward to {NAMESPACE}/svc/api",
                        f.port
                    )
                },
            )
    }

    /// A client of the API, as the keeper: a global viewer once an agent is
    /// placed.
    pub async fn control(&self, cluster: &Cluster) -> anyhow::Result<tenir_substrate::Control> {
        let config = self.config(cluster)?;
        Ok(tenir_substrate::Control::connect(&config).await?)
    }
}

fn write_private(path: &std::path::Path, bytes: &[u8]) -> anyhow::Result<()> {
    std::fs::write(path, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// How many keys the JSON Web Key Set in `body` holds, as the keeper's
/// probe counts them: each key an object with a `kty`.
pub fn key_count(body: &[u8]) -> Result<usize, String> {
    let set: Value =
        serde_json::from_slice(body).map_err(|e| format!("the answer is no JSON: {e}"))?;
    let keys = set["keys"]
        .as_array()
        .ok_or_else(|| "the answer is no key set: it has no `keys`".to_owned())?;
    if let Some(i) = keys
        .iter()
        .position(|k| !k["kty"].as_str().is_some_and(|t| !t.is_empty()))
    {
        return Err(format!(
            "the answer is no key set: its key {i} is not an object with a `kty`"
        ));
    }
    Ok(keys.len())
}

/// An HTTPS GET of `https://<service>.<namespace>.svc<path>` through a
/// port-forward to the Service, its certificate verified for that name by
/// Substrate's `servicedns` trust bundle and nothing else, no redirect
/// followed: the status and the body, or why none came.
pub async fn https_get(
    cluster: &Cluster,
    namespace: &str,
    service: &str,
    port: u16,
    path: &str,
) -> anyhow::Result<Result<(u16, Vec<u8>), String>> {
    let ca = servicedns_bundle(cluster)?;
    let forward = cluster.port_forward(namespace, &format!("svc/{service}"), port)?;
    let host = format!("{service}.{namespace}.svc");
    let roots = reqwest::Certificate::from_pem_bundle(&std::fs::read(&ca)?)?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .tls_certs_only(roots)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .resolve(
            &host,
            std::net::SocketAddr::from(([127, 0, 0, 1], forward.port)),
        )
        .build()?;
    let url = format!("https://{host}:{}{path}", forward.port);
    Ok(match client.get(&url).send().await {
        Ok(answer) => {
            let status = answer.status().as_u16();
            match answer.bytes().await {
                Ok(body) => Ok((status, body.to_vec())),
                Err(e) => Err(format!("{e:#}")),
            }
        }
        Err(e) => Err(format!("{e:#}")),
    })
}

/// A plain HTTP GET to one pod's port, through a port-forward to the pod,
/// with `host` as the request's host: the status and the body, or why none
/// came. A port-forward enters the pod itself, so a network policy does not
/// stand in its way: what this reads, the keeper reads from its own
/// namespace in a cluster.
pub async fn pod_get(
    cluster: &Cluster,
    namespace: &str,
    pod: &str,
    port: u16,
    host: &str,
    path: &str,
) -> anyhow::Result<Result<(u16, String), String>> {
    let forward = cluster.port_forward(namespace, &format!("pod/{pod}"), port)?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()?;
    let url = format!("http://127.0.0.1:{}{path}", forward.port);
    Ok(
        match client
            .get(&url)
            .header(reqwest::header::HOST, host)
            .send()
            .await
        {
            Ok(answer) => {
                let status = answer.status().as_u16();
                match answer.text().await {
                    Ok(body) => Ok((status, body)),
                    Err(e) => Err(format!("{e:#}")),
                }
            }
            Err(e) => Err(format!("{e:#}")),
        },
    )
}
