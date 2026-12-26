// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The state of an onboarding: what is done and what was chosen, in
//! `~/.config/tenir/onboard/<cluster>.json`, beside `login.json`, readable by
//! the person alone. A key is a file beside it, and the state holds its
//! path, never a key, a token or a client secret: `save` refuses a state that
//! holds anything the secret filter finds. What the record should hold, such
//! as the team's share, goes into the charter, not here.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, bail};
use serde::{Deserialize, Serialize};
use tenir_record::name::Name;

use super::plan::StepId;
use crate::cmd::for_models::{Given, Models, Purpose};
use crate::cmd::login::Context;

/// The state's format; a newer one is refused, not overwritten.
pub const VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct State {
    pub version: u32,
    pub cluster: String,
    #[serde(default)]
    pub chosen: Choices,
    /// The steps done, by their names, with when.
    #[serde(default)]
    pub done: BTreeMap<String, Done>,
    #[serde(default, skip_serializing_if = "Apps::is_empty")]
    pub apps: Apps,
    /// The record repository the step `record` made or found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<super::record::Made>,
    /// The gate the step `gate` set up on the record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<super::gate::Made>,
    /// What the step `images` copied into the cluster's registry: Tenir's
    /// own image, pinned by digest, for the step `install`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<super::images::Made>,
    /// Where the keeper answers, which the step `install` keeps once the
    /// keeper is ready: its Service on the cluster. The step `context` gives
    /// it to the other commands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keeper: Option<crate::cmd::login::Keeper>,
    /// When the person agreed to the changes onboarding asks about first.
    #[serde(default, skip_serializing_if = "Agreed::is_empty")]
    pub agreed: Agreed,
    /// When `down` took Tenir off the cluster, until it is installed again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taken_off: Option<jiff::Timestamp>,
}

/// The person's word before the first change on each side, given once:
/// at a prompt, or with `--yes`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Agreed {
    /// To install Tenir on the cluster, through the person's context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster: Option<jiff::Timestamp>,
    /// To create the record repository and set up the gate on GitHub.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github: Option<jiff::Timestamp>,
}

impl Agreed {
    fn is_empty(&self) -> bool {
        self.cluster.is_none() && self.github.is_none()
    }
}

/// What the person chose, or took as the default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Choices {
    /// What the cluster is for, where the person said it. Without it, tasks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<Purpose>,
    /// What the person said of the GPUs of a cluster for models.
    #[serde(default, skip_serializing_if = "Given::is_empty")]
    pub gpus: Given,
    /// What the charter says of that cluster, once the step `preflight` read
    /// it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models: Option<Models>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    /// The context of the person's kubeconfig that onboarding installs Tenir
    /// through, once the step `preflight` read the cluster through it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// The kubeconfig that holds the context, when it is not the one
    /// `kubectl` would use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kubeconfig: Option<PathBuf>,
    /// The registry Tenir pushes wrapped images to, as the record's charter
    /// names it in `registry.wraps`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry: Option<String>,
    /// The mirror and the Secrets that go with the registry, as the
    /// charter's `registry` names them.
    #[serde(default, skip_serializing_if = "RegistryNames::is_empty")]
    pub registry_names: RegistryNames,
    /// The credentials' files that a state of 0.8.0 or 0.8.1 kept, by their
    /// paths. This release reads none of them: they fill in the commands
    /// that make the registry's Secrets, and nothing else.
    #[serde(default, skip_serializing_if = "super::credentials::Files::is_empty")]
    pub registry_auth: super::credentials::Files,
    /// Agent Substrate's storage settings for snapshots, for the record's
    /// charter, once the step `preflight` judged them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_storage: Option<tenir_record::charter::SnapshotSettings>,
    /// The bucket and keys' file that a state of 0.8.0 or 0.8.1 kept. This release
    /// reads no key file: before the record, onboarding stops on it and
    /// says what to give instead; once the record's charter names that
    /// bucket, the step `install` waits for its Secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<LegacyBucket>,
    /// The nodes' image credential provider, for the record's charter, once
    /// the step `preflight` read the cluster.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_credential_provider: Option<tenir_record::charter::ImageCredentialProvider>,
    /// The volume of Agent Substrate's database, for the record's charter,
    /// once the step `preflight` judged the cluster with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database_volume: Option<tenir_record::charter::DatabaseVolume>,
    /// The repository Tenir's own image came from, once the step `gate` or
    /// `images` used it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_repository: Option<String>,
}

/// What goes with the registry Tenir pushes wrapped images to: a mirror
/// that pack images are pulled from, and the Secrets that the person made in
/// Tenir's namespace, each by its name. Tenir reads none of them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryNames {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror: Option<String>,
    /// The Secret the wrap Jobs push with. Without it,
    /// `tenir-registry-push`. Kept as `push`, `read` and `pull`: names that
    /// say "secret" beside a value read as a credential to the secret
    /// filter, which then refuses to write the state.
    #[serde(default, rename = "push", skip_serializing_if = "Option::is_none")]
    pub push_secret: Option<String>,
    #[serde(default, rename = "read", skip_serializing_if = "Option::is_none")]
    pub read_secret: Option<String>,
    #[serde(default, rename = "pull", skip_serializing_if = "Option::is_none")]
    pub pull_secret: Option<String>,
}

impl RegistryNames {
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    /// The charter's `registry`, with `wraps`.
    pub fn registry(&self, wraps: &str) -> anyhow::Result<tenir_record::charter::Registry> {
        crate::cmd::registry_secrets::registry(
            Some(wraps),
            self.mirror.as_deref(),
            self.push_secret.as_deref(),
            self.read_secret.as_deref(),
            self.pull_secret.as_deref(),
        )?
        .ok_or_else(|| anyhow::anyhow!("no registry is named"))
    }
}

/// The bucket for snapshots as a state of 0.8.0 or 0.8.1 kept it, with its keys'
/// file by its path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyBucket {
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
    pub keys: PathBuf,
}

impl LegacyBucket {
    /// The bucket as a charter of 0.8.0 or 0.8.1 names it, if it reads as one.
    pub fn charter_form(&self) -> Option<tenir_record::charter::SnapshotBucket> {
        use tenir_record::values::{BucketName, StorageEndpoint, StorageRegion};
        Some(tenir_record::charter::SnapshotBucket {
            endpoint: StorageEndpoint::parse(&self.endpoint).ok()?,
            bucket: BucketName::parse(&self.bucket).ok()?,
            region: StorageRegion::parse(&self.region).ok(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Done {
    pub at: jiff::Timestamp,
    /// What the step found or made, in a line, such as an ID; never a secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// The two GitHub apps, once made: their IDs, and the paths of their keys'
/// files, which the person alone can read.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Apps {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify: Option<App>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenir: Option<App>,
    /// The loopback port the apps were made to come back to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}

impl Apps {
    fn is_empty(&self) -> bool {
        self.verify.is_none() && self.tenir.is_none() && self.port.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct App {
    pub id: u64,
    pub slug: String,
    pub client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installation_id: Option<u64>,
    /// The private key's file.
    pub key_file: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret_file: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_secret_file: Option<PathBuf>,
}

impl App {
    /// Whether its key's file is there.
    pub fn kept(&self) -> bool {
        self.key_file.is_file()
    }
}

impl State {
    pub fn new(cluster: &str) -> Self {
        Self {
            version: VERSION,
            cluster: cluster.to_owned(),
            chosen: Choices::default(),
            done: BTreeMap::new(),
            apps: Apps::default(),
            record: None,
            gate: None,
            images: None,
            keeper: None,
            agreed: Agreed::default(),
            taken_off: None,
        }
    }

    /// What the other commands need to know of the cluster, once the record
    /// and both apps are made.
    pub fn context(&self) -> Option<Context> {
        let (record, verify, tenir) = (
            self.record.as_ref()?,
            self.apps.verify.as_ref()?,
            self.apps.tenir.as_ref()?,
        );
        Some(Context {
            cluster: Some(self.cluster.clone()),
            record: Some(record.repository.clone()),
            client_id: Some(tenir.client_id.clone()),
            client_secret_file: tenir.client_secret_file.clone(),
            verify_app: Some(verify.id),
            keeper: self
                .keeper
                .clone()
                .map(|keeper| keeper.through(self.chosen.kubeconfig.as_deref())),
        })
    }

    pub fn is_done(&self, step: StepId) -> bool {
        self.done.contains_key(step.name())
    }

    /// The step done, with its note as onboarding shows it: a note can
    /// quote GitHub, such as a pull request's title, and is printed again.
    pub fn mark_done(&mut self, step: StepId, note: Option<String>) {
        self.done.insert(
            step.name().to_owned(),
            Done {
                at: jiff::Timestamp::now(),
                note: note.as_deref().map(super::shown::shown),
            },
        );
    }

    /// Whether Tenir was taken off the cluster, and not put back. Up to
    /// 0.9.0, `down` left no word of it: then the gate, or a step after it,
    /// is done, and nothing is left of the images' step, which comes before
    /// the gate, nor of the install.
    pub fn is_taken_off(&self) -> bool {
        let undone = self.keeper.is_none()
            && self.agreed.cluster.is_none()
            && !self.is_done(StepId::Images)
            && !self.is_done(StepId::Install);
        self.taken_off.is_some()
            || (undone
                && [
                    StepId::Gate,
                    StepId::Sample,
                    StepId::Build,
                    StepId::Placement,
                ]
                .iter()
                .any(|step| self.is_done(*step)))
    }

    /// Whether every step is done, which the last one says.
    pub fn is_finished(&self) -> bool {
        self.is_done(match self.chosen.purpose.unwrap_or_default() {
            Purpose::Tasks => StepId::Kept,
            Purpose::Models => StepId::Context,
        })
    }

    /// What the charter says of a cluster for models.
    pub fn models(&self) -> Option<&Models> {
        let models = self.chosen.models.as_ref();
        models.filter(|_| self.chosen.purpose == Some(Purpose::Models))
    }

    /// The same, once the record's charter says it.
    pub fn written(&self) -> Option<&Models> {
        self.models().filter(|_| self.is_done(StepId::Record))
    }

    /// The command that declares a first model on a cluster for models.
    pub fn declare_a_model(&self) -> Option<String> {
        let team = self.chosen.team.as_deref();
        Some(self.models()?.declare(
            team.unwrap_or(super::plan::DEFAULT_TEAM),
            &crate::cmd::known::flag_for(Some(&self.cluster)),
        ))
    }

    pub fn undo(&mut self, step: StepId) {
        self.done.remove(step.name());
    }
}

/// Where states are kept: `onboard/` beside `login.json`.
#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn beside_login() -> anyhow::Result<Self> {
        let login = crate::cmd::login::path()?;
        let dir = login
            .parent()
            .context("the sign-in's file has no folder")?
            .join("onboard");
        Ok(Self { dir })
    }

    #[cfg(test)]
    pub fn at(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn path(&self, cluster: &str) -> PathBuf {
        self.dir.join(format!("{cluster}.json"))
    }

    /// The folder beside the state where its keys' files go.
    pub fn keys(&self, cluster: &str) -> PathBuf {
        self.dir.join(cluster)
    }

    /// The clusters with a state here.
    pub fn clusters(&self) -> anyhow::Result<Vec<String>> {
        let entries = match std::fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e).with_context(|| format!("reading {}", self.dir.display())),
        };
        let mut clusters: Vec<String> = entries
            .filter_map(Result::ok)
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                let cluster = name.strip_suffix(".json")?;
                Name::new(cluster).ok().map(|_| cluster.to_owned())
            })
            .collect();
        clusters.sort();
        Ok(clusters)
    }

    pub fn load(&self, cluster: &str) -> anyhow::Result<Option<State>> {
        let path = self.path(cluster);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let state: State = serde_json::from_str(&text)
            .with_context(|| format!("reading the onboarding state {}", path.display()))?;
        if state.version > VERSION {
            bail!(
                "{} was written by a newer tenir, in format {}; this one reads format {VERSION}",
                path.display(),
                state.version
            );
        }
        if state.cluster != cluster {
            bail!(
                "{} is the state of the cluster {}, not {cluster}",
                path.display(),
                state.cluster
            );
        }
        // Onboarding made a kind cluster and the gate's runner on this
        // machine before it took the person's cluster, and the record's
        // workflow ran on that runner.
        let earlier: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
        let made_here = ["kind-cluster", "runner"]
            .iter()
            .any(|step| state.done.contains_key(*step))
            || !earlier["kind"].is_null()
            || !earlier["runner"].is_null()
            || !earlier["record"]["runnerLabel"].is_null();
        if made_here {
            bail!(
                "{} was made by an earlier tenir onboard, which made a kind cluster and the gate's runner on this machine: take them down with that release's tenir onboard down, then move {} away and onboard again with --context naming a cluster of yours",
                path.display(),
                path.display()
            );
        }
        Ok(Some(state))
    }

    /// Writes the state whole, or not at all: to a file beside it, renamed
    /// over it once written. Refuses a state that holds a secret.
    pub fn save(&self, state: &State) -> anyhow::Result<PathBuf> {
        Name::new(&state.cluster).context("the state's cluster")?;
        let text = serde_json::to_string_pretty(state)?;
        refuse_secrets(&text)?;
        self.private_dir()?;
        let path = self.path(&state.cluster);
        let partial = self.dir.join(format!(".{}.json.partial", state.cluster));
        let _ = std::fs::remove_file(&partial);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&partial)
            .with_context(|| format!("writing {}", partial.display()))?;
        file.write_all(text.as_bytes())?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&partial, &path).with_context(|| format!("writing {}", path.display()))?;
        Ok(path)
    }

    /// The folder, made readable by the person alone.
    fn private_dir(&self) -> anyhow::Result<()> {
        private_dir(&self.dir)
    }
}

/// A cluster that an onboarding on this machine knows.
#[derive(Debug, Clone)]
pub struct KnownState {
    pub cluster: String,
    pub context: Context,
    pub taken_off: Option<jiff::Timestamp>,
}

/// The onboardings that could not be read, by their clusters, with why.
pub type Unread = Vec<(String, String)>;

/// The clusters that the onboardings on this machine know, and the
/// onboardings that could not be read.
pub fn known_states() -> anyhow::Result<(Vec<KnownState>, Unread)> {
    let store = Store::beside_login()?;
    let (mut known, mut unread) = (Vec::new(), Vec::new());
    for cluster in store.clusters()? {
        match store.load(&cluster) {
            Ok(Some(state)) => known.extend(state.context().map(|context| KnownState {
                cluster,
                context,
                taken_off: state.taken_off,
            })),
            Ok(None) => {}
            Err(e) => unread.push((cluster, format!("{e:#}"))),
        }
    }
    Ok((known, unread))
}

/// The apps that the onboardings of other clusters than `cluster` made, with
/// the cluster of each.
pub fn others_apps(store: &Store, cluster: &str) -> Vec<(String, String)> {
    let mut apps = Vec::new();
    for other in store.clusters().unwrap_or_default() {
        if other == cluster {
            continue;
        }
        if let Ok(Some(state)) = store.load(&other) {
            let made = [state.apps.verify, state.apps.tenir].into_iter().flatten();
            apps.extend(made.map(|app| (app.slug, other.clone())));
        }
    }
    apps
}

/// A folder made, or found, and left readable by the person alone: a
/// folder another step made first is closed too.
pub fn private_dir(dir: &Path) -> anyhow::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
        .with_context(|| format!("making {} private", dir.display()))
}

/// An error when the text holds what looks like a key, a token or a
/// secret; the error names the kind and never the value.
fn refuse_secrets(text: &str) -> anyhow::Result<()> {
    let filtered = tenir_secrets::filter(text);
    let mut kinds: Vec<String> = filtered.findings.iter().map(|f| f.rule.clone()).collect();
    if text.contains("-----BEGIN") {
        kinds.push("private-key".to_owned());
    }
    if github_token(text) {
        kinds.push("github-token".to_owned());
    }
    if kinds.is_empty() {
        return Ok(());
    }
    kinds.sort();
    kinds.dedup();
    bail!(
        "the onboarding state would hold a secret ({}), so it was not written; it keeps the paths of keys' files, never their contents",
        kinds.join(", ")
    )
}

/// A GitHub token's shape: `gh` and one of `opusr`, `_`, then 20 or more
/// letters and digits.
fn github_token(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.windows(4).enumerate().any(|(i, w)| {
        w[0] == b'g'
            && w[1] == b'h'
            && b"opusr".contains(&w[2])
            && w[3] == b'_'
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
            && bytes[i + 4..]
                .iter()
                .take_while(|b| b.is_ascii_alphanumeric())
                .count()
                >= 20
    })
}

/// The mode of a file or folder's permission bits, for the tests.
#[cfg(test)]
pub fn mode(path: &std::path::Path) -> u32 {
    std::fs::metadata(path)
        .expect("metadata")
        .permissions()
        .mode()
        & 0o777
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_readable_by_the_person_alone_and_read_back() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let store = Store::at(dir.path().join("onboard"));
        assert!(store.load("tenir").expect("load").is_none());
        let mut state = State::new("tenir");
        state.chosen.owner = Some("alice".into());
        state.mark_done(StepId::Owner, None);
        let path = store.save(&state).expect("save");
        assert_eq!(path, dir.path().join("onboard/tenir.json"));
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(&dir.path().join("onboard")), 0o700);
        assert_eq!(store.load("tenir").expect("load"), Some(state));
        assert_eq!(store.clusters().expect("clusters"), ["tenir"]);
    }

    #[test]
    fn a_partial_write_leaves_the_last_state() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let store = Store::at(dir.path());
        let state = State::new("tenir");
        store.save(&state).expect("save");
        // A run killed while writing leaves its partial file, never a cut state.
        std::fs::write(
            dir.path().join(".tenir.json.partial"),
            "{\"version\": 1, \"clus",
        )
        .expect("write");
        assert_eq!(store.load("tenir").expect("load"), Some(state.clone()));
        store.save(&state).expect("save over the partial file");
        assert_eq!(store.clusters().expect("clusters"), ["tenir"]);
    }

    #[test]
    fn a_secret_is_never_written() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let store = Store::at(dir.path());
        let before = State::new("tenir");
        store.save(&before).expect("save");
        for planted in [
            "ghu_16C7e42F292c6912E7710c838347Ae178B4a",
            "-----BEGIN RSA PRIVATE KEY-----",
            "gho_aB3dE5fG7hI9jK1lM3nO5pQ7rS9tU1vW3xY5",
        ] {
            let mut state = before.clone();
            state.chosen.team = Some(planted.into());
            let error = store.save(&state).expect_err("refused").to_string();
            assert!(error.contains("would hold a secret"), "{error}");
            assert!(!error.contains(planted), "the error never names the secret");
            assert_eq!(
                store.load("tenir").expect("load"),
                Some(before.clone()),
                "nothing was written"
            );
        }
    }

    #[test]
    fn a_newer_format_is_refused() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        std::fs::write(
            dir.path().join("tenir.json"),
            r#"{"version": 2, "cluster": "tenir"}"#,
        )
        .expect("write");
        let error = Store::at(dir.path()).load("tenir").expect_err("refused");
        assert!(error.to_string().contains("newer tenir"), "{error}");
    }

    #[test]
    fn a_state_that_made_a_kind_cluster_is_refused_with_what_to_do() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        std::fs::write(
            dir.path().join("tenir.json"),
            r#"{"version": 1, "cluster": "tenir", "done": {"kind-cluster": {"at": "2026-11-30T10:00:00Z"}}, "kind": {"context": "kind-tenir"}}"#,
        )
        .expect("write");
        let error = Store::at(dir.path()).load("tenir").expect_err("refused");
        let error = error.to_string();
        assert!(error.contains("made a kind cluster"), "{error}");
        assert!(error.contains("tenir onboard down"), "{error}");
        assert!(error.contains("move"), "{error}");
    }

    #[test]
    fn token_shapes() {
        assert!(github_token("x ghp_abcdefghijklmnopqrstuvwxyz0123456789 y"));
        assert!(!github_token("tenir-ghost_of_a_name"));
        assert!(!github_token("ghp_short"));
    }
}
