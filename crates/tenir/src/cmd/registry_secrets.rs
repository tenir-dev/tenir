// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The charter's `registry` as `tenir preflight` and `tenir onboard` take
//! it: where Tenir pushes the images it builds, an optional mirror that pack
//! images are pulled from, and the Secrets that ops made in Tenir's
//! namespace for that registry. Tenir reads no credential file and writes no
//! Secret: it checks that each Secret is there, from its metadata alone.

use std::path::Path;

use anyhow::Context as _;
use k8s_openapi::api::core::v1::Secret;
use tenir_cluster::Reader;
use tenir_record::Name;
use tenir_record::charter::Registry;
use tenir_record::values::RegistryPath;

use super::snapshot_storage::shell_word;

/// The push Secret's name when none is given: the one onboarding wrote
/// before the charter named it.
pub const DEFAULT_PUSH_SECRET: &str = "tenir-registry-push";

/// The Secrets' type, which the wrap Jobs and the keeper mount.
pub const SECRET_TYPE: &str = "kubernetes.io/dockerconfigjson";

/// Tenir's namespace, as its pack names it by default, where the registry's
/// Secrets must be.
pub fn namespace() -> String {
    super::packs()
        .map(|packs| super::install::namespace(&packs, "tenir"))
        .ok()
        .filter(|namespace| !namespace.is_empty())
        .unwrap_or_else(|| "tenir-system".to_owned())
}

/// The charter's `registry`, from flags: `wraps` and the push Secret are
/// needed for any of it, the rest is optional. `None` without `wraps`.
pub fn registry(
    wraps: Option<&str>,
    mirror: Option<&str>,
    push_secret: Option<&str>,
    read_secret: Option<&str>,
    pull_secret: Option<&str>,
) -> anyhow::Result<Option<Registry>> {
    let Some(wraps) = wraps else {
        if let Some(flag) = [
            (mirror, "--mirror"),
            (push_secret, "--push-secret"),
            (read_secret, "--read-secret"),
            (pull_secret, "--pull-secret"),
        ]
        .iter()
        .find_map(|(given, flag)| given.map(|_| *flag))
        {
            anyhow::bail!(
                "{flag} goes with --registry, the registry Tenir pushes wrapped images to"
            );
        }
        return Ok(None);
    };
    let path = |flag: &str, text: &str| {
        RegistryPath::parse(text.trim_end_matches('/'))
            .map_err(anyhow::Error::msg)
            .with_context(|| flag.to_owned())
    };
    let name = |flag: &str, text: &str| {
        Name::new(text)
            .map_err(anyhow::Error::new)
            .with_context(|| format!("{flag} names a Secret"))
    };
    Ok(Some(Registry {
        wraps: path("--registry", wraps)?,
        mirror: mirror.map(|m| path("--mirror", m)).transpose()?,
        push_secret: name("--push-secret", push_secret.unwrap_or(DEFAULT_PUSH_SECRET))?,
        read_secret: read_secret.map(|s| name("--read-secret", s)).transpose()?,
        pull_secret: pull_secret.map(|s| name("--pull-secret", s)).transpose()?,
    }))
}

/// The commands that make each of `secrets` in Tenir's namespace, through
/// `context` and `kubeconfig` when given, each from the file beside it, or
/// from a placeholder for the person's own Docker configuration. The first
/// makes the namespace, which `tenir install` keeps as it finds it.
pub fn secret_commands(
    secrets: &[(&str, Option<&Path>)],
    context: Option<&str>,
    kubeconfig: Option<&str>,
) -> String {
    let mut kubectl = String::from("kubectl");
    if let Some(kubeconfig) = kubeconfig {
        kubectl.push_str(&format!(" --kubeconfig {}", shell_word(kubeconfig)));
    }
    if let Some(context) = context {
        kubectl.push_str(&format!(" --context {}", shell_word(context)));
    }
    let namespace = shell_word(&namespace());
    let mut lines = vec![format!("{kubectl} create namespace {namespace}")];
    for (name, file) in secrets {
        let file = file.map_or_else(
            || "<your Docker configuration>".to_owned(),
            |f| shell_word(&f.display().to_string()),
        );
        lines.push(format!(
            "{kubectl} -n {namespace} create secret generic {} --type={SECRET_TYPE} --from-file=.dockerconfigjson={file}",
            shell_word(name)
        ));
    }
    lines.join("\n")
}

/// Whether the Secret `name` is in Tenir's namespace, read from its
/// metadata alone: its data never leaves the cluster.
pub async fn secret_there(reader: &Reader, name: &str) -> Result<bool, String> {
    reader
        .get_metadata_in::<Secret>(&namespace(), name)
        .await
        .map(|found| found.is_some())
        .map_err(|e| e.to_string())
}

/// Of the Secrets `registry` names, those not in Tenir's namespace, in the
/// charter's order. A Secret whose presence cannot be read is not counted
/// missing: preflight says why.
pub async fn missing(reader: &Reader, names: &[&str]) -> Vec<String> {
    let mut missing = Vec::new();
    for name in names {
        if matches!(secret_there(reader, name).await, Ok(false)) {
            missing.push((*name).to_owned());
        }
    }
    missing
}

#[cfg(test)]
mod tests {
    use tenir_record::charter::RegistryUse;

    use super::*;

    #[test]
    fn the_flags_give_the_registry_and_the_push_secret_by_default() {
        let registry = registry(
            Some("registry.example.com/acme/agents/"),
            None,
            None,
            None,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(registry.wraps.as_str(), "registry.example.com/acme/agents");
        assert_eq!(registry.push_secret.as_str(), DEFAULT_PUSH_SECRET);
        assert_eq!(
            RegistryUse::Named(&registry).read_secret(),
            DEFAULT_PUSH_SECRET
        );

        let all = registry_all();
        assert_eq!(
            RegistryUse::Named(&all).named_secrets(),
            [
                "acme-registry-push",
                "acme-registry-read",
                "acme-registry-pull"
            ]
        );
        assert_eq!(
            all.mirror.as_ref().map(RegistryPath::as_str),
            Some("registry.example.com/acme/mirror")
        );
    }

    fn registry_all() -> Registry {
        registry(
            Some("registry.example.com/acme/agents"),
            Some("registry.example.com/acme/mirror"),
            Some("acme-registry-push"),
            Some("acme-registry-read"),
            Some("acme-registry-pull"),
        )
        .unwrap()
        .unwrap()
    }

    #[test]
    fn a_secret_or_a_mirror_without_the_registry_is_refused() {
        assert!(registry(None, None, None, None, None).unwrap().is_none());
        let error = registry(None, None, Some("acme-registry-push"), None, None).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("--push-secret goes with --registry"),
            "{error}"
        );
        let error = registry(
            Some("registry.example.com/acme"),
            None,
            Some("Acme_Push"),
            None,
            None,
        )
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("--push-secret names a Secret"),
            "{error:#}"
        );
    }

    #[test]
    fn the_commands_make_the_namespace_then_each_secret_of_its_type() {
        let file = Path::new("/home/me/push config.json");
        let commands = secret_commands(
            &[
                ("acme-registry-push", Some(file)),
                ("acme-registry-read", None),
            ],
            Some("lab"),
            None,
        );
        assert_eq!(
            commands,
            "kubectl --context lab create namespace tenir-system\n\
             kubectl --context lab -n tenir-system create secret generic acme-registry-push --type=kubernetes.io/dockerconfigjson --from-file=.dockerconfigjson='/home/me/push config.json'\n\
             kubectl --context lab -n tenir-system create secret generic acme-registry-read --type=kubernetes.io/dockerconfigjson --from-file=.dockerconfigjson=<your Docker configuration>"
        );
    }
}
