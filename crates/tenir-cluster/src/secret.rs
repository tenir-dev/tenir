// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A Secret with a random value, created only when it is missing, such as
//! the PostgreSQL password that AX's server and its database share. A pack's
//! Job makes this write with an account allowed nothing else. It never
//! changes a Secret that exists.

use std::collections::BTreeMap;
use std::io::Read;

use k8s_openapi::api::core::v1::Secret;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kube::api::{Api, PostParams};

/// How many random bytes the value holds, written as hex.
const RANDOM_BYTES: usize = 24;

#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    #[error("reading randomness: {0}")]
    Random(#[source] std::io::Error),
    #[error(transparent)]
    Kube(#[from] kube::Error),
}

/// Whether the call created the Secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ensured {
    Created,
    Existed,
}

pub async fn ensure_random(
    client: kube::Client,
    namespace: &str,
    name: &str,
    key: &str,
) -> Result<Ensured, SecretError> {
    let secrets: Api<Secret> = Api::namespaced(client, namespace);
    if secrets.get_opt(name).await?.is_some() {
        return Ok(Ensured::Existed);
    }
    let secret = Secret {
        metadata: ObjectMeta {
            name: Some(name.to_owned()),
            labels: Some(BTreeMap::from([(
                "app.kubernetes.io/managed-by".to_owned(),
                "tenir".to_owned(),
            )])),
            ..ObjectMeta::default()
        },
        string_data: Some(BTreeMap::from([(key.to_owned(), random_hex()?)])),
        ..Secret::default()
    };
    match secrets.create(&PostParams::default(), &secret).await {
        Ok(_) => Ok(Ensured::Created),
        // Another run created it between the read and the write.
        Err(kube::Error::Api(status)) if status.code == 409 => Ok(Ensured::Existed),
        Err(e) => Err(e.into()),
    }
}

/// The same, from inside the cluster, as the pod's own account.
pub async fn ensure_random_in_cluster(
    namespace: &str,
    name: &str,
    key: &str,
) -> Result<Ensured, SecretError> {
    crate::tls();
    let client = kube::Client::try_default().await?;
    ensure_random(client, namespace, name, key).await
}

fn random_hex() -> Result<String, SecretError> {
    let mut bytes = [0u8; RANDOM_BYTES];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(SecretError::Random)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}
