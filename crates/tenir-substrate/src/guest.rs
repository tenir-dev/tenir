// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A command inside a task, through Agent Substrate's router, as `ax ssh`
//! runs it (`docs/reference/upstream.md`, Commands inside a task): the guest services of the task's
//! actor, reached over mTLS with the caller's own pod certificate and the
//! actor named in `ate-target-actor`. The task must have `debug: true`, and
//! the caller's identity must be one that the router allows: AX's or the
//! keeper's.

use std::path::PathBuf;
use std::time::Duration;

use tonic::transport::{Certificate, Channel, ClientTlsConfig, Identity};

use crate::pb::ateenv::v1alpha::process_output::Output;
use crate::pb::ateenv::v1alpha::process_service_client::ProcessServiceClient;
use crate::pb::ateenv::v1alpha::{StartProcessRequest, StreamProcessOutputRequest};

/// The router and the caller's credentials, as a pod mounts them.
#[derive(Debug, Clone)]
pub struct Router {
    pub endpoint: String,
    /// The name its certificate carries.
    pub server_name: String,
    /// The router's certificate authority: the service DNS trust bundle.
    pub ca: PathBuf,
    /// The pod's credential bundle: its private key and certificate chain.
    pub identity: PathBuf,
}

impl Router {
    /// As the keeper's pod mounts them.
    pub fn in_cluster(substrate_namespace: &str) -> Self {
        Self {
            endpoint: format!("https://atenet-router.{substrate_namespace}.svc:443"),
            server_name: format!("atenet-router.{substrate_namespace}.svc"),
            ca: "/run/servicedns-ca/trust-bundle.pem".into(),
            identity: "/run/podidentity.podcert.ate.dev/credential-bundle.pem".into(),
        }
    }
}

/// How a command inside a task ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ran {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// The private key and the certificates of a credential bundle, apart: the
/// kubelet writes them into one file and renews it, so it is read for each
/// connection.
fn split(bundle: &str) -> (String, String) {
    let (mut key, mut certificates) = (String::new(), String::new());
    let mut block = String::new();
    for line in bundle.lines() {
        block.push_str(line);
        block.push('\n');
        if line.starts_with("-----END ") {
            if line.contains("PRIVATE KEY") {
                key.push_str(&block);
            } else {
                certificates.push_str(&block);
            }
            block.clear();
        }
    }
    (key, certificates)
}

/// Runs `command` in `actor`'s sandbox, in `/workspace`, and waits for it
/// for at most `timeout`.
pub async fn run(
    router: &Router,
    atespace: &str,
    actor: &str,
    command: &[String],
    timeout: Duration,
) -> Result<Ran, String> {
    let ca =
        std::fs::read_to_string(&router.ca).map_err(|e| format!("{}: {e}", router.ca.display()))?;
    let bundle = std::fs::read_to_string(&router.identity)
        .map_err(|e| format!("{}: {e}", router.identity.display()))?;
    let (key, certificates) = split(&bundle);
    let tls = ClientTlsConfig::new()
        .ca_certificate(Certificate::from_pem(ca))
        .identity(Identity::from_pem(certificates, key))
        .domain_name(router.server_name.clone());
    // The command has its own time; reaching the router and each call
    // have theirs, so a router that never answers ends in an error.
    let connect = std::time::Duration::from_secs(10);
    let to = Channel::from_shared(router.endpoint.clone())
        .map_err(|e| e.to_string())?
        .tls_config(tls)
        .map_err(|e| e.to_string())?
        .connect_timeout(connect)
        .timeout(timeout + std::time::Duration::from_secs(30));
    let channel = tokio::time::timeout(connect, to.connect())
        .await
        .map_err(|_| {
            format!(
                "reaching the router at {}: no answer within 10s",
                router.endpoint
            )
        })?
        .map_err(|e| format!("reaching the router at {}: {e}", router.endpoint))?;
    let target = format!("{atespace}/{actor}")
        .parse::<tonic::metadata::MetadataValue<_>>()
        .map_err(|e| e.to_string())?;
    let mut client = ProcessServiceClient::new(channel);
    let mut start = tonic::Request::new(StartProcessRequest {
        command: command.to_vec(),
        cwd: "/workspace".into(),
        timeout: Some(prost_types::Duration {
            seconds: i64::try_from(timeout.as_secs()).unwrap_or(i64::MAX),
            nanos: 0,
        }),
        ..StartProcessRequest::default()
    });
    start
        .metadata_mut()
        .insert("ate-target-actor", target.clone());
    let process = client
        .start_process(start)
        .await
        .map_err(|s| format!("starting the command: {}", s.message()))?
        .into_inner();
    let mut follow = tonic::Request::new(StreamProcessOutputRequest {
        process_id: process.process_id,
        follow: true,
        ..StreamProcessOutputRequest::default()
    });
    follow.metadata_mut().insert("ate-target-actor", target);
    let mut stream = client
        .stream_process_output(follow)
        .await
        .map_err(|s| format!("following the command: {}", s.message()))?
        .into_inner();
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let ended = tokio::time::timeout(timeout + Duration::from_secs(10), async {
        while let Some(output) = stream.message().await.map_err(|s| s.message().to_owned())? {
            match output.output {
                Some(Output::Stdout(bytes)) => stdout.extend(bytes),
                Some(Output::Stderr(bytes)) => stderr.extend(bytes),
                Some(Output::Exit(process)) => return Ok(Some(process.exit_code)),
                None => {}
            }
        }
        Ok::<_, String>(None)
    })
    .await
    .map_err(|_| format!("the command ran longer than {}s", timeout.as_secs()))??;
    let exit_code = ended.ok_or("the output ended before the command did")?;
    Ok(Ran {
        exit_code,
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_credential_bundle_splits_into_its_key_and_its_chain() {
        let bundle = "-----BEGIN PRIVATE KEY-----\nAAA\n-----END PRIVATE KEY-----\n-----BEGIN CERTIFICATE-----\nBBB\n-----END CERTIFICATE-----\n-----BEGIN CERTIFICATE-----\nCCC\n-----END CERTIFICATE-----\n";
        let (key, chain) = split(bundle);
        assert_eq!(
            key,
            "-----BEGIN PRIVATE KEY-----\nAAA\n-----END PRIVATE KEY-----\n"
        );
        assert_eq!(chain.matches("BEGIN CERTIFICATE").count(), 2);
    }
}
