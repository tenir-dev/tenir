// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The registry's credentials, from the files the person gives and from
//! nothing else: `--registry-auth`, to push, and `--registry-read-auth`,
//! read-only, to pull. Each is a Docker configuration whose `auths` hold
//! the credentials, or a token file, one line `<user>:<token>`. Tenir reads
//! the file alone: an entry left to a credential helper is refused, and no
//! helper and no keychain is asked. The state keeps the files' paths, never
//! what they hold.
//!
//! From them onboarding writes, beside the state and readable by the person
//! alone, a Docker configuration for the registry alone of each kind: the
//! push one for the sample's push and the keeper's Jobs, the read one for
//! preflight and the keeper, and for the gate's workflow, which pulls
//! Tenir's own image with it. Without a read file the push file serves for
//! reading on the cluster, and never goes to GitHub.

use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use serde::{Deserialize, Serialize};
use tenir_oci::auth::{self, AuthFile};
use tenir_oci::registry::CredentialSource;

/// The Secret, in the keeper's namespace, that the keeper's Jobs push with.
pub const PUSH_SECRET: &str = "tenir-registry-push";
/// The Secret, in the keeper's namespace, that the keeper reads the
/// registry with.
pub const READ_SECRET: &str = "tenir-registry-read";
/// The pull secret Tenir writes for kubelet's pulls, when asked.
pub const PULL_SECRET: &str = "tenir-registry-pull";
/// The record's secret that the gate's workflow signs in with.
pub const RECORD_SECRET: &str = "TENIR_REGISTRY_AUTH";

/// The files the person gave, by their paths.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Files {
    /// `--registry-auth`: the credentials that push to the registry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push: Option<PathBuf>,
    /// `--registry-read-auth`: read-only credentials for the registry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read: Option<PathBuf>,
    /// `--pull-secret`: write the pull secret for kubelet's pulls.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pull_secret: bool,
}

impl Files {
    pub fn is_empty(&self) -> bool {
        self.push.is_none() && self.read.is_none() && !self.pull_secret
    }

    /// The file the registry is read with: the read file, or else the push
    /// file.
    pub fn reader(&self) -> Option<&Path> {
        self.read.as_deref().or(self.push.as_deref())
    }
}

/// The registry's host, as its path begins.
pub fn host(registry: &str) -> &str {
    registry.split('/').next().unwrap_or(registry)
}

/// Reads `path` and checks that it holds credentials for `registry`, in
/// the file itself; the error names the file and what to do, never what
/// it holds.
pub fn check(flag: &str, path: &Path, registry: &str) -> anyhow::Result<AuthFile> {
    let file = auth::read(path).map_err(|e| anyhow::anyhow!("{flag}: {e}"))?;
    match file.entry(path, host(registry)) {
        Ok(Some(_)) => Ok(file),
        Ok(None) => anyhow::bail!(
            "{flag}: {} holds no credentials for {}, the registry {registry} is on",
            path.display(),
            host(registry)
        ),
        Err(e) => anyhow::bail!("{flag}: {e}"),
    }
}

/// Holds every secret the files hold, so that nothing shown shows it.
pub fn hold(files: &Files) {
    for path in [&files.push, &files.read].into_iter().flatten() {
        if let Ok(file) = auth::read(path) {
            for value in file.secret_values() {
                super::shown::hold("registry-credential", &value);
            }
        }
    }
}

/// What the steps use, written from the files for the registry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Prepared {
    /// A folder whose `config.json` holds the push credentials for the
    /// registry alone.
    pub push: Option<PathBuf>,
    /// The file the image copy reads every registry with: the person's own
    /// Docker configuration, which may name more registries than theirs,
    /// or else the push folder's.
    pub copy: Option<PathBuf>,
    /// A folder whose `config.json` holds the read credentials for the
    /// registry alone.
    pub read: Option<PathBuf>,
    /// The read credentials are the push file's.
    pub read_is_push: bool,
}

impl Prepared {
    /// The source the registry is read with.
    pub fn read_source(&self) -> CredentialSource {
        self.read.as_ref().map_or(CredentialSource::None, |dir| {
            CredentialSource::File(dir.join("config.json"))
        })
    }

    /// The source the image copy reads and pushes with.
    pub fn copy_source(&self) -> CredentialSource {
        self.copy
            .clone()
            .map_or(CredentialSource::None, CredentialSource::File)
    }

    /// The source the registry is pushed to with, and no other: what was
    /// written from the push file.
    pub fn push_source(&self, registry: &str) -> CredentialSource {
        self.push
            .as_ref()
            .map_or(CredentialSource::None, |dir| CredentialSource::Registry {
                path: dir.join("config.json"),
                host: host(registry).to_owned(),
            })
    }

    /// The push credentials as a `kubernetes.io/dockerconfigjson` holds
    /// them; empty `auths` without a push file.
    pub fn push_json(&self) -> anyhow::Result<String> {
        config_json(self.push.as_deref())
    }

    /// The read credentials, likewise.
    pub fn read_json(&self) -> anyhow::Result<String> {
        config_json(self.read.as_deref())
    }
}

fn config_json(dir: Option<&Path>) -> anyhow::Result<String> {
    match dir {
        Some(dir) => {
            let file = dir.join("config.json");
            std::fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))
        }
        None => Ok(r#"{"auths":{}}"#.to_owned()),
    }
}

/// Writes the Docker configurations for `registry` from the files, under
/// `keep`, each readable by the person alone.
pub fn prepare(files: &Files, registry: &str, keep: &Path) -> anyhow::Result<Prepared> {
    let mut prepared = Prepared::default();
    let host = host(registry);
    if let Some(path) = &files.push {
        let file = check("--registry-auth", path, registry)?;
        let dir = keep.join("registry-push");
        write(&dir, &file.docker_config_for(path, host)?)?;
        prepared.copy = Some(match file {
            AuthFile::DockerConfig(_) => path.clone(),
            AuthFile::Token { .. } => dir.join("config.json"),
        });
        prepared.push = Some(dir);
    }
    if let Some(path) = files.reader() {
        let flag = if files.read.is_some() {
            "--registry-read-auth"
        } else {
            "--registry-auth"
        };
        let file = check(flag, path, registry)?;
        let dir = keep.join("registry-read");
        write(&dir, &file.docker_config_for(path, host)?)?;
        prepared.read = Some(dir);
        prepared.read_is_push = files.read.is_none();
    }
    Ok(prepared)
}

/// `config.json` in `dir`, both the person's alone.
fn write(dir: &Path, json: &str) -> anyhow::Result<()> {
    super::state::private_dir(dir)?;
    let path = dir.join("config.json");
    let tmp = dir.join(".config.json.new");
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .with_context(|| format!("writing {}", tmp.display()))?;
    out.write_all(json.as_bytes())?;
    out.sync_all()?;
    std::fs::rename(&tmp, &path).with_context(|| format!("writing {}", path.display()))
}

/// The line onboarding says when no read file is given: the push file's
/// credentials never go to GitHub.
pub fn no_sign_in_on_github(registry: &str) -> String {
    format!(
        "No --registry-read-auth: GitHub gets no sign-in for {registry}, since push credentials never go there. The gate needs one only to pull Tenir's own image, when that image is in a private registry; then give read-only credentials with --registry-read-auth."
    )
}

/// The line onboarding says about how the cluster's nodes pull.
pub fn pulls_line(registry: &str, files: &Files) -> String {
    if files.pull_secret {
        format!(
            "The cluster's nodes pull Tenir's own images from {registry} with the pull secret {PULL_SECRET}, which Tenir writes from your read credentials; Agent Substrate's atelet, which pulls the tasks' images, never reads a pull secret: it pulls through the nodes' image credential provider, or anonymously."
        )
    } else {
        format!(
            "The cluster's nodes pull from {registry} as they are set up to: anonymously, or with their own image credential provider, which Agent Substrate's atelet also needs for the tasks' images; --pull-secret writes a pull secret for kubelet's pulls alone."
        )
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    fn file(dir: &Path, name: &str, text: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, text).expect("file");
        path
    }

    #[test]
    fn a_token_file_becomes_a_config_for_the_registry_alone_and_serves_to_read() {
        let dir = tempfile::tempdir().expect("dir");
        let token = file(dir.path(), "token", "robot:not-a-real-token\n");
        let keep = dir.path().join("keep");
        let prepared = prepare(
            &Files {
                push: Some(token),
                ..Files::default()
            },
            "registry.example.net/acme",
            &keep,
        )
        .expect("prepared");
        assert!(prepared.read_is_push);
        let push = prepared.push.clone().expect("push");
        assert_eq!(prepared.copy, Some(push.join("config.json")));
        let json: serde_json::Value =
            serde_json::from_str(&prepared.push_json().expect("json")).expect("JSON");
        assert!(json["auths"]["registry.example.net"]["auth"].is_string());
        assert_eq!(
            prepared.read_json().expect("json"),
            prepared.push_json().expect("json")
        );
        let mode = std::fs::metadata(push.join("config.json"))
            .expect("there")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_docker_config_is_copied_with_whole_and_the_read_file_reads() {
        let dir = tempfile::tempdir().expect("dir");
        let push = file(
            dir.path(),
            "push.json",
            r#"{"auths":{"ghcr.io":{"auth":"dTpw"},"registry.example.net":{"auth":"cHVzaDpwdXNo"}}}"#,
        );
        let read = file(
            dir.path(),
            "read.json",
            r#"{"auths":{"registry.example.net":{"auth":"cmVhZDpyZWFk"}}}"#,
        );
        let prepared = prepare(
            &Files {
                push: Some(push.clone()),
                read: Some(read),
                pull_secret: false,
            },
            "registry.example.net/acme",
            &dir.path().join("keep"),
        )
        .expect("prepared");
        assert!(!prepared.read_is_push);
        assert_eq!(prepared.copy, Some(push));
        assert!(prepared.read_json().expect("json").contains("cmVhZDpyZWFk"));
        assert!(
            !prepared.push_json().expect("json").contains("dTpw"),
            "ghcr.io stays out"
        );
    }

    #[test]
    fn a_helper_or_another_registry_s_file_is_refused_by_its_flag() {
        let dir = tempfile::tempdir().expect("dir");
        let helper = file(
            dir.path(),
            "helper.json",
            r#"{"auths":{"registry.example.net":{}},"credsStore":"osxkeychain"}"#,
        );
        let error = prepare(
            &Files {
                push: Some(helper),
                ..Files::default()
            },
            "registry.example.net/acme",
            &dir.path().join("keep"),
        )
        .expect_err("refused")
        .to_string();
        assert!(error.starts_with("--registry-auth: "), "{error}");
        assert!(error.contains("docker-credential-osxkeychain"), "{error}");
        let other = file(
            dir.path(),
            "other.json",
            r#"{"auths":{"ghcr.io":{"auth":"dTpw"}}}"#,
        );
        let error = prepare(
            &Files {
                read: Some(other),
                ..Files::default()
            },
            "registry.example.net/acme",
            &dir.path().join("keep"),
        )
        .expect_err("refused")
        .to_string();
        assert!(error.starts_with("--registry-read-auth: "), "{error}");
        assert!(
            error.contains("no credentials for registry.example.net"),
            "{error}"
        );
    }

    #[test]
    fn no_file_prepares_nothing_and_pushes_with_empty_auths() {
        let dir = tempfile::tempdir().expect("dir");
        let prepared = prepare(&Files::default(), "r.example/a", dir.path()).expect("prepared");
        assert_eq!(prepared, Prepared::default());
        assert_eq!(prepared.push_json().expect("json"), r#"{"auths":{}}"#);
        assert!(matches!(prepared.read_source(), CredentialSource::None));
    }
}
