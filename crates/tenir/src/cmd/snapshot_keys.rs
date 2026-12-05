// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The keys of the bucket where Agent Substrate keeps sandbox snapshots,
//! from a file the person gives, written to the Secret
//! `ate-snapshot-store-keys` beside the object-store sidecars that read it.
//! No record holds them, and nothing here prints or logs them: errors name a
//! line of the file, never its text.
//!
//! The file holds two lines, as an environment file would:
//!
//! ```text
//! AWS_ACCESS_KEY_ID=...
//! AWS_SECRET_ACCESS_KEY=...
//! ```
//!
//! Blank lines and lines starting with `#` are skipped, and a value may be
//! quoted.

use std::fmt;
use std::path::Path;

use anyhow::{Context, bail};
use k8s_openapi::ByteString;
use k8s_openapi::api::core::v1::{Namespace, Secret};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kube::Client;
use kube::api::{Api, Patch, PatchParams};

/// The Secret both object-store sidecars read the keys from.
pub const SECRET: &str = "ate-snapshot-store-keys";

const ACCESS_KEY: &str = "AWS_ACCESS_KEY_ID";
const SECRET_KEY: &str = "AWS_SECRET_ACCESS_KEY";

/// The bucket's keys. Its `Debug` shows neither.
#[derive(Clone, PartialEq, Eq)]
pub struct Keys {
    access_key_id: String,
    secret_access_key: String,
}

impl fmt::Debug for Keys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Keys { .. }")
    }
}

impl Keys {
    /// Reads the keys from `path`.
    pub fn read(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading the snapshot keys file {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("the snapshot keys file {}", path.display()))
    }

    /// The access key's ID, for a request's signature alone.
    pub(crate) fn access_key_id(&self) -> &str {
        &self.access_key_id
    }

    /// The secret access key, for a request's signature alone.
    pub(crate) fn secret_access_key(&self) -> &str {
        &self.secret_access_key
    }

    /// The keys in a file's text.
    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let mut access = None;
        let mut secret = None;
        for (number, line) in text.lines().enumerate().map(|(i, l)| (i + 1, l.trim())) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let line = line.strip_prefix("export ").unwrap_or(line);
            let Some((name, value)) = line.split_once('=') else {
                bail!("line {number} is not NAME=value");
            };
            let value = value.trim();
            let value = [('"', '"'), ('\'', '\'')]
                .iter()
                .find_map(|(open, close)| value.strip_prefix(*open)?.strip_suffix(*close))
                .unwrap_or(value);
            if value.is_empty() {
                bail!("line {number}: {} is empty", name.trim());
            }
            let slot = match name.trim() {
                ACCESS_KEY => &mut access,
                SECRET_KEY => &mut secret,
                other => bail!(
                    "line {number} names {other:?}; the file holds {ACCESS_KEY} and {SECRET_KEY} only"
                ),
            };
            if slot.replace(value.to_owned()).is_some() {
                bail!("line {number} names {} a second time", name.trim());
            }
        }
        match (access, secret) {
            (Some(access_key_id), Some(secret_access_key)) => Ok(Self {
                access_key_id,
                secret_access_key,
            }),
            (None, _) => bail!("it has no {ACCESS_KEY}"),
            (_, None) => bail!("it has no {SECRET_KEY}"),
        }
    }

    /// The keys from the environment, as a Secret gives them to a pod:
    /// `get` reads a variable. An error names the variable, never a value.
    pub fn from_env(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<Self> {
        let read = |name: &str| match get(name) {
            Some(value) if !value.is_empty() => Ok(value),
            _ => Err(anyhow::anyhow!("the environment has no {name}")),
        };
        Ok(Self {
            access_key_id: read(ACCESS_KEY)?,
            secret_access_key: read(SECRET_KEY)?,
        })
    }

    /// The Secret's data: both keys, under the variables' names.
    pub fn data(&self) -> std::collections::BTreeMap<String, ByteString> {
        [
            (ACCESS_KEY, &self.access_key_id),
            (SECRET_KEY, &self.secret_access_key),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), ByteString(v.as_bytes().to_vec())))
        .collect()
    }

    /// The Secret that holds them, in `namespace`.
    pub fn secret(&self, namespace: &str) -> Secret {
        Secret {
            metadata: ObjectMeta {
                name: Some(SECRET.to_owned()),
                namespace: Some(namespace.to_owned()),
                labels: Some(
                    [(
                        "app.kubernetes.io/managed-by".to_owned(),
                        "tenir".to_owned(),
                    )]
                    .into(),
                ),
                ..ObjectMeta::default()
            },
            type_: Some("Opaque".to_owned()),
            data: Some(self.data()),
            ..Secret::default()
        }
    }
}

/// Writes the keys to the Secret [`SECRET`] in `namespace`, creating the
/// namespace when the cluster has none of that name, and replacing keys
/// that are there already, so that keys change by running it again. What it
/// returns names the Secret, never the keys.
pub async fn write(client: &Client, namespace: &str, keys: &Keys) -> anyhow::Result<String> {
    let params = PatchParams::apply(super::apply::FIELD_MANAGER).force();
    let namespaces: Api<Namespace> = Api::all(client.clone());
    if namespaces
        .get_opt(namespace)
        .await
        .with_context(|| format!("reading the namespace {namespace}"))?
        .is_none()
    {
        let wanted = Namespace {
            metadata: ObjectMeta {
                name: Some(namespace.to_owned()),
                ..ObjectMeta::default()
            },
            ..Namespace::default()
        };
        namespaces
            .patch(namespace, &params, &Patch::Apply(&wanted))
            .await
            .with_context(|| format!("creating the namespace {namespace}"))?;
    }
    let secrets: Api<Secret> = Api::namespaced(client.clone(), namespace);
    // The error kube gives names the request, not its body.
    secrets
        .patch(SECRET, &params, &Patch::Apply(&keys.secret(namespace)))
        .await
        .with_context(|| format!("writing the Secret {namespace}/{SECRET}"))?;
    Ok(format!(
        "Wrote the snapshot bucket's keys to the Secret {namespace}/{SECRET}; restart atelet and ate-api-server for new keys to take effect on a running install."
    ))
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    use super::*;

    const ACCESS: &str = "AKIAEXAMPLEACCESS0001";
    const SECRET_VALUE: &str = "s3cr3t/EXAMPLE+value=0002";

    fn file() -> String {
        format!(
            "# The bucket's keys\nAWS_ACCESS_KEY_ID={ACCESS}\nexport AWS_SECRET_ACCESS_KEY=\"{SECRET_VALUE}\"\n"
        )
    }

    fn no_keys(text: &str) {
        assert!(
            !text.contains(ACCESS) && !text.contains(SECRET_VALUE),
            "a key shows: {text}"
        );
    }

    #[test]
    fn the_file_s_two_keys_are_read() {
        let keys = Keys::parse(&file()).unwrap();
        assert_eq!(keys.access_key_id, ACCESS);
        assert_eq!(keys.secret_access_key, SECRET_VALUE);
        let secret = keys.secret("ate-system");
        let data = secret.data.unwrap();
        assert_eq!(data["AWS_ACCESS_KEY_ID"].0, ACCESS.as_bytes());
        assert_eq!(data["AWS_SECRET_ACCESS_KEY"].0, SECRET_VALUE.as_bytes());
        assert_eq!(secret.metadata.name.as_deref(), Some(SECRET));
    }

    #[test]
    fn a_wrong_file_is_refused_without_showing_a_key() {
        for (text, why) in [
            (
                format!("AWS_ACCESS_KEY_ID={ACCESS}\n"),
                "no AWS_SECRET_ACCESS_KEY",
            ),
            (
                format!("AWS_SECRET_ACCESS_KEY={SECRET_VALUE}\n"),
                "no AWS_ACCESS_KEY_ID",
            ),
            (
                format!("{ACCESS}\n{SECRET_VALUE}\n"),
                "line 1 is not NAME=value",
            ),
            (
                format!("{}AWS_SESSION_TOKEN={SECRET_VALUE}\n", file()),
                "line 4 names \"AWS_SESSION_TOKEN\"",
            ),
            (
                format!("{}AWS_ACCESS_KEY_ID={SECRET_VALUE}\n", file()),
                "a second time",
            ),
            ("AWS_ACCESS_KEY_ID=\n".to_owned(), "is empty"),
        ] {
            let error = format!("{:#}", Keys::parse(&text).unwrap_err());
            assert!(error.contains(why), "{error}");
            no_keys(&error);
        }
    }

    #[test]
    fn the_keys_are_read_from_the_environment_a_pod_has() {
        fn env(
            access: Option<&'static str>,
            secret: Option<&'static str>,
        ) -> impl Fn(&str) -> Option<String> {
            move |name: &str| match name {
                "AWS_ACCESS_KEY_ID" => access.map(str::to_owned),
                "AWS_SECRET_ACCESS_KEY" => secret.map(str::to_owned),
                _ => None,
            }
        }
        let keys = Keys::from_env(env(Some(ACCESS), Some(SECRET_VALUE))).unwrap();
        assert_eq!(keys, Keys::parse(&file()).unwrap());
        for (get, why) in [
            (env(None, Some(SECRET_VALUE)), "no AWS_ACCESS_KEY_ID"),
            (env(Some(ACCESS), Some("")), "no AWS_SECRET_ACCESS_KEY"),
        ] {
            let error = format!("{:#}", Keys::from_env(get).unwrap_err());
            assert!(error.contains(why), "{error}");
            no_keys(&error);
        }
    }

    #[test]
    fn the_keys_never_show_in_debug_output() {
        let keys = Keys::parse(&file()).unwrap();
        no_keys(&format!("{keys:?}"));
        no_keys(&format!("{keys:#?}"));
    }

    #[tokio::test]
    async fn the_secret_is_written_and_what_is_said_names_no_key() {
        let server = MockServer::start().await;
        let bodies: Arc<Mutex<Vec<String>>> = Arc::default();
        let not_found = ResponseTemplate::new(404).set_body_json(json!({
            "kind": "Status", "apiVersion": "v1", "metadata": {},
            "status": "Failure", "reason": "NotFound", "code": 404, "message": "not found",
        }));
        Mock::given(method("GET"))
            .and(path("/api/v1/namespaces/ate-system"))
            .respond_with(not_found)
            .mount(&server)
            .await;
        let seen = bodies.clone();
        Mock::given(method("PATCH"))
            .respond_with(move |request: &Request| {
                let body = String::from_utf8_lossy(&request.body).into_owned();
                seen.lock()
                    .unwrap()
                    .push(format!("{} {body}", request.url.path()));
                ResponseTemplate::new(200).set_body_raw(request.body.clone(), "application/json")
            })
            .mount(&server)
            .await;
        let config = kube::Config::new(server.uri().parse().unwrap());
        let client = Client::try_from(config).unwrap();
        let keys = Keys::parse(&file()).unwrap();
        let said = write(&client, "ate-system", &keys).await.unwrap();
        assert!(
            said.contains("ate-system/ate-snapshot-store-keys"),
            "{said}"
        );
        no_keys(&said);

        let bodies = bodies.lock().unwrap();
        assert_eq!(
            bodies.len(),
            2,
            "the namespace, then the Secret: {bodies:?}"
        );
        assert!(bodies[0].starts_with("/api/v1/namespaces/ate-system "));
        let (url, body) = bodies[1].split_once(' ').unwrap();
        assert_eq!(
            url,
            "/api/v1/namespaces/ate-system/secrets/ate-snapshot-store-keys"
        );
        let secret: Secret = serde_json::from_str(body).unwrap();
        let data = secret.data.unwrap();
        assert_eq!(data["AWS_ACCESS_KEY_ID"].0, ACCESS.as_bytes());
        assert_eq!(data["AWS_SECRET_ACCESS_KEY"].0, SECRET_VALUE.as_bytes());
    }

    #[tokio::test]
    async fn a_refused_write_names_the_secret_and_no_key() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "apiVersion": "v1", "kind": "Namespace", "metadata": { "name": "ate-system" },
            })))
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .respond_with(ResponseTemplate::new(403).set_body_json(json!({
                "kind": "Status", "apiVersion": "v1", "metadata": {},
                "status": "Failure", "reason": "Forbidden", "code": 403, "message": "forbidden",
            })))
            .mount(&server)
            .await;
        let config = kube::Config::new(server.uri().parse().unwrap());
        let client = Client::try_from(config).unwrap();
        let keys = Keys::parse(&file()).unwrap();
        let error = format!(
            "{:#}",
            write(&client, "ate-system", &keys).await.unwrap_err()
        );
        assert!(
            error.contains("ate-system/ate-snapshot-store-keys"),
            "{error}"
        );
        no_keys(&error);
    }
}
