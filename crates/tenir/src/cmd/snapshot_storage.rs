// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The charter's `snapshotStorage` as `tenir init`, `tenir preflight` and
//! `tenir onboard` take it: Agent Substrate's storage settings and the
//! environment of its object-store plugin, under their own names, which
//! Tenir passes on unchanged, and the Secret that ops made in `ate-system`
//! for the store's keys. Tenir reads no key file and writes no Secret: it
//! checks that the Secret is there, from its metadata alone.

use std::collections::BTreeMap;

use anyhow::bail;
use k8s_openapi::api::core::v1::Secret;
use tenir_cluster::Reader;
use tenir_record::Name;
use tenir_record::charter::{SNAPSHOT_LOCATION, SnapshotSettings};

/// Where the object-store plugin sidecars run, and so where the Secret they
/// read must be: Agent Substrate's namespace, as its pack names it by
/// default. A new install takes it; `platform.yaml` may set another later.
pub fn namespace() -> String {
    super::packs()
        .map(|packs| super::install::namespace(&packs, "agent-substrate"))
        .ok()
        .filter(|namespace| !namespace.is_empty())
        .unwrap_or_else(|| "ate-system".to_owned())
}

/// The flags of the charter's `snapshotStorage`.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct SnapshotStorageArgs {
    /// One of Agent Substrate's storage settings, KEY=VALUE, under the
    /// installer's own name: storage.snapshotLocation, which is needed,
    /// such as s3://acme-snapshots/ or gs://acme-snapshots/, the other
    /// storage.* settings, and gcp.projectID. Repeat it for each.
    #[arg(long = "snapshot-setting", value_name = "KEY=VALUE")]
    pub snapshot_setting: Vec<String>,
    /// One variable of the object-store plugin's environment, NAME=VALUE,
    /// such as ATE_STORAGE_BACKEND=s3 or AWS_ENDPOINT_URL=https://.... The
    /// plugin speaks S3 and GCS; without any, GCS. Repeat it for each.
    #[arg(long = "snapshot-plugin-env", value_name = "NAME=VALUE")]
    pub snapshot_plugin_env: Vec<String>,
    /// A Secret you made in ate-system whose keys become the plugin's
    /// environment too, such as an S3 store's AWS_ACCESS_KEY_ID and
    /// AWS_SECRET_ACCESS_KEY. Tenir checks that it is there and never reads it.
    #[arg(long, value_name = "NAME")]
    pub snapshot_secret: Option<String>,
}

impl SnapshotStorageArgs {
    /// The `snapshotStorage` these flags give, checked as the charter
    /// checks it; none without them.
    pub fn storage(&self) -> anyhow::Result<Option<SnapshotSettings>> {
        storage(
            &self.snapshot_setting,
            &self.snapshot_plugin_env,
            self.snapshot_secret.as_deref(),
        )
    }
}

/// The `snapshotStorage` that `--snapshot-setting`, `--snapshot-plugin-env`
/// and `--snapshot-secret` give, checked as the charter checks it; none
/// when none is given.
pub fn storage(
    settings: &[String],
    plugin: &[String],
    secret: Option<&str>,
) -> anyhow::Result<Option<SnapshotSettings>> {
    if settings.is_empty() && plugin.is_empty() && secret.is_none() {
        return Ok(None);
    }
    if settings.is_empty() {
        bail!(
            "--snapshot-plugin-env and --snapshot-secret go with Agent Substrate's storage settings: give --snapshot-setting {SNAPSHOT_LOCATION}=<location> at least"
        );
    }
    let storage = SnapshotSettings {
        settings: pairs("--snapshot-setting", settings)?,
        plugin: pairs("--snapshot-plugin-env", plugin)?,
        secret: secret
            .map(|name| {
                Name::new(name).map_err(|e| anyhow::anyhow!("--snapshot-secret {name:?}: {e}"))
            })
            .transpose()?,
    };
    if let Some((field, problem)) = storage.problems().into_iter().next() {
        let flag = match field.split_once('.') {
            Some(("settings", key)) => format!("--snapshot-setting {key}"),
            Some(("plugin", name)) => format!("--snapshot-plugin-env {name}"),
            _ => "--snapshot-setting".to_owned(),
        };
        bail!("{flag}: {problem}");
    }
    Ok(Some(storage))
}

/// The `KEY=VALUE` pairs of a repeated flag, each key once.
fn pairs(flag: &str, given: &[String]) -> anyhow::Result<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    for pair in given {
        let Some((key, value)) = pair.split_once('=') else {
            bail!("{flag} {pair:?}: give KEY=VALUE");
        };
        if map.insert(key.to_owned(), value.to_owned()).is_some() {
            bail!("{flag} {key}: is given twice");
        }
    }
    Ok(map)
}

/// The charter's `snapshotStorage`, as YAML lines.
pub fn charter_lines(storage: &SnapshotSettings) -> String {
    let quoted = |value: &str| serde_json::to_string(value).expect("a string is JSON");
    let mut out = String::from("snapshotStorage:\n  settings:\n");
    for (key, value) in &storage.settings {
        out.push_str(&format!("    {key}: {}\n", quoted(value)));
    }
    if !storage.plugin.is_empty() {
        out.push_str("  plugin:\n");
        for (name, value) in &storage.plugin {
            // A name such as ON or NULL reads as a flag or as nothing unquoted.
            out.push_str(&format!("    {}: {}\n", quoted(name), quoted(value)));
        }
    }
    if let Some(secret) = &storage.secret {
        out.push_str(&format!("  secret: {secret}\n"));
    }
    out
}

/// The commands that make the Secret `name` in Agent Substrate's
/// namespace, through the context and kubeconfig given, from a file of
/// `NAME=VALUE` lines: `file`, or the person's own.
pub fn secret_commands(
    name: &str,
    context: Option<&str>,
    kubeconfig: Option<&str>,
    file: Option<&std::path::Path>,
) -> String {
    let mut kubectl = String::from("kubectl");
    if let Some(kubeconfig) = kubeconfig {
        kubectl.push_str(&format!(" --kubeconfig {}", shell_word(kubeconfig)));
    }
    if let Some(context) = context {
        kubectl.push_str(&format!(" --context {}", shell_word(context)));
    }
    let namespace = shell_word(&namespace());
    let name = shell_word(name);
    let file = file.map_or_else(
        || "<your file>".to_owned(),
        |f| shell_word(&f.display().to_string()),
    );
    format!(
        "{kubectl} create namespace {namespace}\n{kubectl} -n {namespace} create secret generic {name} --from-env-file={file}"
    )
}

/// `text` as one word of a POSIX shell: as it is when it holds nothing the
/// shell reads as its own, else in single quotes.
pub(crate) fn shell_word(text: &str) -> String {
    let plain = !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_./:=@%+,-".contains(&b));
    if plain {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

/// Whether the Secret `name` is in Agent Substrate's namespace, read from
/// its metadata alone: its data never leaves the cluster.
pub async fn secret_there(reader: &Reader, name: &str) -> Result<bool, String> {
    reader
        .get_metadata_in::<Secret>(&namespace(), name)
        .await
        .map(|found| found.is_some())
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn nothing_given_is_no_storage() {
        assert_eq!(storage(&[], &[], None).unwrap(), None);
    }

    #[test]
    fn the_flags_give_settings_environment_and_secret() {
        let storage = storage(
            &strings(&[
                "storage.snapshotLocation=s3://acme-snapshots/",
                "storage.bucketName=acme-snapshots",
            ]),
            &strings(&[
                "ATE_STORAGE_BACKEND=s3",
                "AWS_ENDPOINT_URL=https://fsn1.your-objectstorage.com",
            ]),
            Some("acme-snapshot-keys"),
        )
        .unwrap()
        .expect("storage");
        assert_eq!(storage.location(), Some("s3://acme-snapshots/"));
        assert_eq!(
            charter_lines(&storage),
            "snapshotStorage:\n  settings:\n    storage.bucketName: \"acme-snapshots\"\n    storage.snapshotLocation: \"s3://acme-snapshots/\"\n  plugin:\n    \"ATE_STORAGE_BACKEND\": \"s3\"\n    \"AWS_ENDPOINT_URL\": \"https://fsn1.your-objectstorage.com\"\n  secret: acme-snapshot-keys\n"
        );
    }

    #[test]
    fn the_flags_are_checked_as_the_charter_is() {
        let refused = |settings: &[&str], plugin: &[&str], secret: Option<&str>| {
            storage(&strings(settings), &strings(plugin), secret)
                .expect_err("refused")
                .to_string()
        };
        assert!(refused(&[], &["ATE_STORAGE_BACKEND=s3"], None).contains("--snapshot-setting"),);
        assert!(
            refused(&["storage.bucketName=acme"], &[], None)
                .contains("storage.snapshotLocation is missing")
        );
        assert!(
            refused(
                &["namespace=acme", "storage.snapshotLocation=s3://a/"],
                &[],
                None
            )
            .starts_with(
                "--snapshot-setting namespace: is not one of Agent Substrate's storage settings"
            )
        );
        assert!(
            refused(
                &["storage.snapshotLocation=s3://a/\nkind: Secret"],
                &[],
                None
            )
            .contains("a line break")
        );
        assert!(
            refused(&["storage.snapshotLocation=s3://a/"], &["1BAD=x"], None)
                .starts_with("--snapshot-plugin-env 1BAD:")
        );
        assert!(
            refused(
                &["storage.snapshotLocation=s3://a/"],
                &["AWS_SECRET_ACCESS_KEY=x"],
                None
            )
            .contains("looks like a credential")
        );
        // A value is written as a JSON string, so a query string passes.
        assert!(
            storage(
                &strings(&["storage.snapshotLocation=s3://a/"]),
                &strings(&["AWS_ENDPOINT_URL=https://s3.example.com/?x=1&y=%20#z"]),
                None
            )
            .is_ok()
        );
        assert!(
            refused(
                &["storage.snapshotLocation=s3://a/"],
                &[],
                Some("Not_A_Name")
            )
            .starts_with("--snapshot-secret")
        );
        assert!(refused(&["storage.snapshotLocation"], &[], None).contains("KEY=VALUE"));
        assert!(
            refused(
                &[
                    "storage.snapshotLocation=s3://a/",
                    "storage.snapshotLocation=s3://b/"
                ],
                &[],
                None
            )
            .contains("given twice")
        );
    }

    #[test]
    fn the_commands_name_the_context_and_the_secret() {
        assert_eq!(
            secret_commands("acme-snapshot-keys", Some("lab"), None, None),
            "kubectl --context lab create namespace ate-system\nkubectl --context lab -n ate-system create secret generic acme-snapshot-keys --from-env-file=<your file>"
        );
        // Paths with spaces or quotes stay one word each.
        assert_eq!(
            secret_commands(
                "snapshot-keys",
                Some("lab"),
                Some("/home/al ice/kube config"),
                Some(std::path::Path::new("/home/al ice/o'keys.env"))
            ),
            "kubectl --kubeconfig '/home/al ice/kube config' --context lab create namespace ate-system\nkubectl --kubeconfig '/home/al ice/kube config' --context lab -n ate-system create secret generic snapshot-keys --from-env-file='/home/al ice/o'\\''keys.env'"
        );
    }
}
