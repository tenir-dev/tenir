// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The charter: one cluster's limits, written by ops.
//!
//! ```yaml
//! kind: Charter
//! version: v1alpha1
//! cluster: lab
//! state: active                 # active | held
//! bot: tenir[bot]               # the identity Tenir's changes come from
//! people:
//!   ops: [avery]
//!   teams: { growth: [alice, bob] }
//! mayRun: [{ type: task, sandbox: gvisor }]
//! allocations:
//!   growth: { cpu: "4", memory: 8Gi, atOnce: 3 }
//!   draft:  { cpu: "1", memory: 2Gi, atOnce: 1, expiresAfter: 72h }
//! reach:
//!   growth: { credentials: [growth-openai], hosts: [api.github.com] }
//! mustReuse: { gitops: argo-cd }
//! registry: { wraps: ghcr.io/acme/agents, pushSecret: acme-registry-push }
//! authority: { workload-same-version: alone, platform-patch: alone, ... }
//! pins: [{ component: ax, version: 68877621f9e2, until: 2027-01-31 }]
//! notify: { ops: tenir-notify-ops, teams: { growth: tenir-notify-growth } }
//! slack: { channels: [C0123456789], actForPeople: false }
//! console: { address: https://tenir.example.com, actForPeople: false }
//! snapshotStorage: { endpoint: https://fsn1.your-objectstorage.com, bucket: acme-ate-snapshots, region: fsn1 }
//! imageCredentialProvider: { config: /etc/kubelet/credential-providers.yaml, binDir: /usr/libexec/kubelet-plugins }
//! databaseVolume: { size: 100Gi, storageClass: standard-rwo }
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};

use crate::Version;
use crate::name::Name;
use crate::parse::{Errors, FieldError, Validate};
use crate::values::{
    BucketName, ConsoleAddress, Date, Duration, Host, Login, NodePath, Quantity, RegistryPath,
    SlackChannel, StorageClassName, StorageEndpoint, StorageRegion,
};

/// The key under `allocations` that holds the allocation for draft
/// workloads and trial runs. It cannot be a team's name.
pub const DRAFT: &str = "draft";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Charter {
    pub kind: CharterKind,
    pub version: Version,
    /// The cluster this charter governs. It names the file:
    /// `charter/<cluster>.yaml`.
    pub cluster: Name,
    /// `held` stops every change from Tenir until ops sets `active` again.
    #[serde(default)]
    pub state: CharterState,
    /// The login that Tenir's pull requests come from.
    pub bot: Login,
    pub people: People,
    /// The kinds of workload that may run on the cluster.
    pub may_run: Vec<MayRun>,
    /// Each team's share of the cluster, and the `draft` allocation.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub allocations: BTreeMap<Name, Allocation>,
    /// What each team's workloads may reach.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub reach: BTreeMap<Name, Reach>,
    /// What each credential named under `reach` is, by name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub credentials: BTreeMap<Name, Credential>,
    /// What Tenir must reuse instead of installing its own.
    #[serde(default)]
    pub must_reuse: MustReuse,
    /// The registry Tenir pushes the images it builds to, the Secrets it
    /// uses there, and where pack images are pulled from. Without it, Tenir
    /// wraps no team's image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry: Option<Registry>,
    /// For every class of change, whether Tenir may make it alone, must ask
    /// the owning crew, or must never make it.
    pub authority: BTreeMap<AuthorityClass, Authority>,
    /// Components that must stay where they are.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pins: Vec<Pin>,
    /// The secrets that hold each crew's webhook address.
    #[serde(default)]
    pub notify: Notify,
    /// Tenir in Slack. Without it, Tenir is in no channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slack: Option<Slack>,
    /// Tenir's console, in this cluster. Without it, no console runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub console: Option<Console>,
    /// The S3-compatible bucket where Agent Substrate keeps sandbox
    /// snapshots. Its keys are not in the record: `tenir install
    /// --snapshot-keys` puts them on the cluster.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_storage: Option<SnapshotStorage>,
    /// The nodes' image credential provider, for a registry that asks the
    /// nodes to sign in. Without it, Agent Substrate pulls sandbox images
    /// anonymously.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_credential_provider: Option<ImageCredentialProvider>,
    /// The volume of Agent Substrate's database, which its installer makes
    /// once, on a new install. Without it, 500Gi from the cluster's default
    /// StorageClass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database_volume: Option<DatabaseVolume>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum CharterKind {
    Charter,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum CharterState {
    #[default]
    Active,
    Held,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct People {
    /// The ops crew. At least one person.
    pub ops: Vec<Login>,
    /// The AI crew, by team.
    #[serde(default)]
    pub teams: BTreeMap<Name, Vec<Login>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MayRun {
    #[serde(rename = "type")]
    pub kind: WorkloadType,
    pub sandbox: Sandbox,
}

/// The kinds of workload. This release runs tasks only.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum WorkloadType {
    Task,
}

/// The sandboxes a workload may run in. This release uses gVisor only.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Sandbox {
    Gvisor,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Allocation {
    pub cpu: Quantity,
    pub memory: Quantity,
    /// How many runs may exist at once.
    pub at_once: u32,
    /// How long a draft workload lives. Only the `draft` allocation has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_after: Option<Duration>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Reach {
    /// Credentials the team's workloads may have injected, by name.
    #[serde(default)]
    pub credentials: Vec<Name>,
    /// Hosts the team's workloads may call.
    #[serde(default)]
    pub hosts: Vec<Host>,
}

/// A credential: a Secret of its name in each team's runs namespace,
/// `tenir-runs-<team>`, labelled `ax.io/credential: "true"`, which ops
/// create. The egress gateway puts its value into one header of the
/// requests to one host, so the task never holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Credential {
    /// The host whose requests get it, named without a wildcard.
    pub host: Host,
    /// The header it replaces.
    #[serde(default = "Credential::default_header")]
    pub header: String,
    /// What goes before the value, such as `Bearer` and a space for `Authorization`.
    #[serde(default = "Credential::default_prefix")]
    pub prefix: String,
    /// The Secret's key that holds the value.
    #[serde(default = "Credential::default_key")]
    pub key: String,
    /// The environment variable that the agent reads its key from. It gets
    /// a placeholder, so that the agent sends the header at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
}

impl Credential {
    fn default_header() -> String {
        "Authorization".into()
    }

    fn default_prefix() -> String {
        "Bearer ".into()
    }

    fn default_key() -> String {
        "token".into()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MustReuse {
    /// The GitOps engine already on the cluster. Without it, Tenir installs
    /// Argo CD.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gitops: Option<GitOps>,
    /// The older form of `registry`: one registry that Tenir pushes the
    /// images it wraps to and pulls every pack image from, with the Secrets
    /// tenir-registry-push and tenir-registry-read. A charter names the
    /// registry here or under `registry`, not both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry: Option<RegistryPath>,
}

/// The registry, as the user set it up: Tenir pushes what it builds there,
/// with a Secret the user made, and pulls pack images from a mirror only
/// when the charter names one. The Secrets are in Tenir's namespace,
/// `tenir-system`, of type `kubernetes.io/dockerconfigjson`. Tenir reads
/// none of their values itself: the pods that use them mount them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Registry {
    /// Where Tenir pushes the images it builds: each team's wrapped image.
    pub wraps: RegistryPath,
    /// Where every pack image is pulled from, under the digest the release
    /// pins. The user copies the images in, with `tenir copy-images` if
    /// they like. Without it, each image is pulled from where the release
    /// pins it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror: Option<RegistryPath>,
    /// The Secret that the wrap Jobs push to `wraps` with.
    pub push_secret: Name,
    /// The Secret that the keeper reads `wraps`, the declared images and
    /// Tenir's releases with. Without it, `pushSecret`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_secret: Option<Name>,
    /// The Secret that Tenir's service accounts name for kubelet's pulls.
    /// Without it, the nodes pull as they are set up to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_secret: Option<Name>,
}

/// The registry a charter names, in either form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistryUse<'a> {
    /// `registry`, with the Secrets the user named.
    Named(&'a Registry),
    /// `mustReuse.registry`: one registry for the wraps and the pack
    /// images, with the fixed Secrets that onboarding used to write. It
    /// means what it did before `registry` came: the keeper reads with
    /// [`RegistryUse::OLDER_READ_SECRET`] while that Secret is there.
    Older(&'a RegistryPath),
}

impl<'a> RegistryUse<'a> {
    /// The push Secret of `mustReuse.registry`.
    pub const OLDER_PUSH_SECRET: &'static str = "tenir-registry-push";
    /// The read Secret of `mustReuse.registry`.
    pub const OLDER_READ_SECRET: &'static str = "tenir-registry-read";

    /// Where Tenir pushes the images it wraps.
    pub fn wraps(self) -> &'a RegistryPath {
        match self {
            RegistryUse::Named(registry) => &registry.wraps,
            RegistryUse::Older(path) => path,
        }
    }

    /// Where pack images are pulled from, when not from where the release
    /// pins them.
    pub fn mirror(self) -> Option<&'a RegistryPath> {
        match self {
            RegistryUse::Named(registry) => registry.mirror.as_ref(),
            RegistryUse::Older(path) => Some(path),
        }
    }

    /// The Secret the wrap Jobs push with.
    pub fn push_secret(self) -> &'a str {
        match self {
            RegistryUse::Named(registry) => registry.push_secret.as_str(),
            RegistryUse::Older(_) => Self::OLDER_PUSH_SECRET,
        }
    }

    /// The Secret the keeper reads the registry with.
    pub fn read_secret(self) -> &'a str {
        match self {
            RegistryUse::Named(registry) => registry
                .read_secret
                .as_ref()
                .unwrap_or(&registry.push_secret)
                .as_str(),
            RegistryUse::Older(_) => Self::OLDER_READ_SECRET,
        }
    }

    /// The Secret Tenir's service accounts and Jobs name for kubelet's
    /// pulls. `mustReuse.registry` names none in what Tenir renders: a pull
    /// secret that onboarding wrote stays where it put it.
    pub fn pull_secret(self) -> Option<&'a str> {
        match self {
            RegistryUse::Named(registry) => registry.pull_secret.as_ref().map(Name::as_str),
            RegistryUse::Older(_) => None,
        }
    }

    /// The Secrets the charter names, each once, in the order push, read,
    /// pull. `mustReuse.registry` names none.
    pub fn named_secrets(self) -> Vec<&'a str> {
        let RegistryUse::Named(registry) = self else {
            return Vec::new();
        };
        let mut secrets = vec![registry.push_secret.as_str()];
        for secret in [&registry.read_secret, &registry.pull_secret]
            .into_iter()
            .flatten()
        {
            if !secrets.contains(&secret.as_str()) {
                secrets.push(secret.as_str());
            }
        }
        secrets
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum GitOps {
    ArgoCd,
}

/// The classes of change whose authority the charter sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum AuthorityClass {
    /// Recreate or resize a workload inside its allocation.
    WorkloadSameVersion,
    /// A patch release of a component.
    PlatformPatch,
    /// A minor release, a new AX commit, anything with a data migration.
    PlatformUpgrade,
    /// The first install of a component.
    PlatformInstall,
    /// Replacing one component with another.
    PlatformSwap,
    /// Removing a component.
    PlatformRemove,
    /// A new host or credential.
    Reach,
    /// More than a team's share.
    Allocation,
    /// A new team on the cluster.
    Team,
}

impl AuthorityClass {
    pub const ALL: [AuthorityClass; 9] = [
        AuthorityClass::WorkloadSameVersion,
        AuthorityClass::PlatformPatch,
        AuthorityClass::PlatformUpgrade,
        AuthorityClass::PlatformInstall,
        AuthorityClass::PlatformSwap,
        AuthorityClass::PlatformRemove,
        AuthorityClass::Reach,
        AuthorityClass::Allocation,
        AuthorityClass::Team,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            AuthorityClass::WorkloadSameVersion => "workload-same-version",
            AuthorityClass::PlatformPatch => "platform-patch",
            AuthorityClass::PlatformUpgrade => "platform-upgrade",
            AuthorityClass::PlatformInstall => "platform-install",
            AuthorityClass::PlatformSwap => "platform-swap",
            AuthorityClass::PlatformRemove => "platform-remove",
            AuthorityClass::Reach => "reach",
            AuthorityClass::Allocation => "allocation",
            AuthorityClass::Team => "team",
        }
    }
}

impl fmt::Display for AuthorityClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Read from a plain string so that an error under `authority` names the
/// class it is about.
impl<'de> Deserialize<'de> for AuthorityClass {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        const NAMES: &[&str] = &[
            "workload-same-version",
            "platform-patch",
            "platform-upgrade",
            "platform-install",
            "platform-swap",
            "platform-remove",
            "reach",
            "allocation",
            "team",
        ];
        let text = String::deserialize(d)?;
        Self::ALL
            .into_iter()
            .find(|class| class.as_str() == text)
            .ok_or_else(|| serde::de::Error::unknown_variant(&text, NAMES))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Authority {
    /// Tenir may make the change alone, once its checks pass.
    Alone,
    /// Tenir must ask the crew that owns the change.
    Ask,
    /// Tenir must never make the change.
    Never,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Pin {
    /// The component, by the name of its pack.
    pub component: Name,
    /// The version or commit it stays at.
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<Date>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Notify {
    /// The secret that holds the ops crew's webhook address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ops: Option<Name>,
    /// For each team, the secret that holds its webhook address.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub teams: BTreeMap<Name, Name>,
}

/// Tenir in Slack, for a cluster whose team created Tenir's Slack app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Slack {
    /// The channels Tenir speaks and answers in. Everyone in them reads
    /// what Tenir says about this cluster.
    pub channels: Vec<SlackChannel>,
    /// Whether a person who connected their account at the Git host may act
    /// from Slack, in their own name. Without it, Tenir only tells, answers
    /// and prepares there.
    #[serde(default)]
    pub act_for_people: bool,
}

/// Tenir's console: pages in the cluster where whoever can read the record
/// repository signs in with GitHub, sees what Tenir keeps, asks it, starts
/// runs and has Tenir prepare changes. Ops make its address reachable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Console {
    /// Where people open it, and where GitHub sends them back once they
    /// have signed in: HTTPS, or HTTP on the machine's own address for a
    /// port-forward.
    pub address: ConsoleAddress,
    /// Whether a person who is signed in may act there in their own name,
    /// as the CLI would: answer, accept, approve, pin, hold, release and
    /// retire what the charter lets them. Without it, the console keeps no
    /// one's GitHub sign-in.
    #[serde(default)]
    pub act_for_people: bool,
}

/// Where Agent Substrate keeps sandbox snapshots: a bucket in any
/// S3-compatible object store. The cluster's object-store sidecars reach it
/// at the endpoint, with the keys of the Secret `ate-snapshot-store-keys`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct SnapshotStorage {
    /// Where the object store answers, such as
    /// `https://fsn1.your-objectstorage.com`.
    pub endpoint: StorageEndpoint,
    /// The bucket, which must exist.
    pub bucket: BucketName,
    /// The store's region. Without it, `us-east-1`, which stores with no
    /// regions of their own accept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<StorageRegion>,
}

impl SnapshotStorage {
    /// The region the store is asked in.
    pub fn region(&self) -> &str {
        self.region
            .as_ref()
            .map_or("us-east-1", StorageRegion::as_str)
    }
}

/// The kubelet's image credential provider, as it is set up on the nodes.
/// Agent Substrate's `atelet` uses it to pull sandbox images.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ImageCredentialProvider {
    /// The provider's config file on the nodes.
    pub config: NodePath,
    /// The folder of the provider's plugins on the nodes.
    pub bin_dir: NodePath,
}

/// The volume of Agent Substrate's bundled PostgreSQL. The installer makes
/// it on a new install, and an installed platform keeps it as it was made.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct DatabaseVolume {
    /// Its size, at least 1Gi. Without it, upstream's 500Gi.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<Quantity>,
    /// The StorageClass it is made from. Without it, the cluster's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_class: Option<StorageClassName>,
}

impl DatabaseVolume {
    /// The smallest volume the database is given.
    pub const MIN_SIZE: &'static str = "1Gi";

    /// Why `size` cannot be the database's volume, if it cannot.
    pub fn size_problem(size: &Quantity) -> Option<String> {
        let least = Quantity::parse(Self::MIN_SIZE).expect("a quantity");
        if !size.millis().is_multiple_of(1000) {
            Some(format!("{} is not a whole number of bytes", size.as_str()))
        } else if size < &least {
            Some(format!(
                "{} is smaller than {}, too small for the database",
                size.as_str(),
                Self::MIN_SIZE
            ))
        } else {
            None
        }
    }
}

impl Charter {
    pub fn is_held(&self) -> bool {
        self.state == CharterState::Held
    }

    /// The registry the charter names, under `registry` or in the older
    /// `mustReuse.registry`.
    pub fn registry(&self) -> Option<RegistryUse<'_>> {
        match (&self.registry, &self.must_reuse.registry) {
            (Some(registry), _) => Some(RegistryUse::Named(registry)),
            (None, Some(path)) => Some(RegistryUse::Older(path)),
            (None, None) => None,
        }
    }

    pub fn is_ops(&self, login: &str) -> bool {
        self.people.ops.iter().any(|l| l.matches(login))
    }

    pub fn is_member(&self, team: &Name, login: &str) -> bool {
        self.people
            .teams
            .get(team)
            .is_some_and(|members| members.iter().any(|l| l.matches(login)))
    }

    pub fn is_bot(&self, login: &str) -> bool {
        self.bot.matches(login)
    }

    /// The authority for a class. A valid charter covers every class; a
    /// missing entry means Tenir must ask.
    pub fn authority(&self, class: AuthorityClass) -> Authority {
        self.authority
            .get(&class)
            .copied()
            .unwrap_or(Authority::Ask)
    }

    pub fn draft_allocation(&self) -> Option<&Allocation> {
        self.allocations
            .iter()
            .find(|(k, _)| k.as_str() == DRAFT)
            .map(|(_, a)| a)
    }

    pub fn team_allocation(&self, team: &Name) -> Option<&Allocation> {
        if team.as_str() == DRAFT {
            return None;
        }
        self.allocations.get(team)
    }

    pub fn allows(&self, kind: WorkloadType, sandbox: Sandbox) -> bool {
        self.may_run
            .iter()
            .any(|m| m.kind == kind && m.sandbox == sandbox)
    }
}

impl Validate for Charter {
    fn validate(&self) -> Vec<FieldError> {
        let mut errors = Errors::default();
        let is_team = |name: &Name| self.people.teams.contains_key(name);

        if self.people.ops.is_empty() {
            errors.push("people.ops", "at least one person must be ops");
        }
        let mut bot_check = |field: String, login: &Login| {
            if login.matches(self.bot.as_str()) {
                errors.push(
                    field,
                    format!("{login} is the bot, and Tenir cannot approve its own changes"),
                );
            }
        };
        for (i, login) in self.people.ops.iter().enumerate() {
            bot_check(format!("people.ops[{i}]"), login);
        }
        for (team, members) in &self.people.teams {
            for (i, login) in members.iter().enumerate() {
                bot_check(format!("people.teams.{team}[{i}]"), login);
            }
        }
        duplicates(&mut errors, "people.ops", &self.people.ops);
        for (team, members) in &self.people.teams {
            let field = format!("people.teams.{team}");
            if team.as_str() == DRAFT {
                errors.push(
                    &field,
                    "draft names the draft allocation and cannot be a team",
                );
            }
            if members.is_empty() {
                errors.push(&field, "a team needs at least one member");
            }
            duplicates(&mut errors, &field, members);
        }

        if self.may_run.is_empty() {
            errors.push("mayRun", "at least one kind of workload must be allowed");
        }
        let kinds: Vec<_> = self.may_run.iter().map(|m| (m.kind, m.sandbox)).collect();
        duplicates(&mut errors, "mayRun", &kinds);

        for (key, allocation) in &self.allocations {
            let field = format!("allocations.{key}");
            let draft = key.as_str() == DRAFT;
            if !draft && !is_team(key) {
                errors.push(&field, format!("{key} is not a team under people.teams"));
            }
            if allocation.cpu.millis() == 0 {
                errors.push(format!("{field}.cpu"), "must be more than zero");
            }
            if allocation.memory.millis() == 0 {
                errors.push(format!("{field}.memory"), "must be more than zero");
            }
            if allocation.at_once == 0 {
                errors.push(format!("{field}.atOnce"), "must be at least 1");
            }
            match &allocation.expires_after {
                Some(_) if !draft => errors.push(
                    format!("{field}.expiresAfter"),
                    "only the draft allocation expires",
                ),
                Some(d) if d.seconds() == 0 => {
                    errors.push(format!("{field}.expiresAfter"), "must be longer than zero");
                }
                _ => {}
            }
        }

        for (team, reach) in &self.reach {
            let field = format!("reach.{team}");
            if !is_team(team) {
                errors.push(&field, format!("{team} is not a team under people.teams"));
            }
            duplicates(
                &mut errors,
                &format!("{field}.credentials"),
                &reach.credentials,
            );
            duplicates(&mut errors, &format!("{field}.hosts"), &reach.hosts);
        }

        for (name, credential) in &self.credentials {
            let field = format!("credentials.{name}");
            let token = |s: &str| {
                !s.is_empty()
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            };
            if !token(&credential.header) {
                errors.push(format!("{field}.header"), "must be an HTTP header name");
            }
            if !token(&credential.key.replace('.', "")) {
                errors.push(format!("{field}.key"), "must be a Secret key");
            }
            if credential.prefix.chars().any(char::is_control) {
                errors.push(
                    format!("{field}.prefix"),
                    "must not hold control characters",
                );
            }
            if let Some(env) = &credential.env {
                let valid = env.bytes().enumerate().all(|(i, b)| {
                    b.is_ascii_uppercase() || b == b'_' || (i > 0 && b.is_ascii_digit())
                });
                if env.is_empty() || !valid {
                    errors.push(
                        format!("{field}.env"),
                        "must be an environment variable such as OPENAI_API_KEY",
                    );
                }
            }
        }

        for class in AuthorityClass::ALL {
            if !self.authority.contains_key(&class) {
                errors.push(
                    format!("authority.{class}"),
                    "missing: the authority table must cover every class",
                );
            }
        }

        let mut pinned = BTreeSet::new();
        for (i, pin) in self.pins.iter().enumerate() {
            if pin.version.trim().is_empty() {
                errors.push(format!("pins[{i}].version"), "must not be empty");
            }
            if !pinned.insert(&pin.component) {
                errors.push(
                    format!("pins[{i}].component"),
                    format!("{} is pinned more than once", pin.component),
                );
            }
        }

        for team in self.notify.teams.keys() {
            if !is_team(team) {
                errors.push(
                    format!("notify.teams.{team}"),
                    format!("{team} is not a team under people.teams"),
                );
            }
        }

        if let Some(slack) = &self.slack {
            if slack.channels.is_empty() {
                errors.push("slack.channels", "at least one channel must be named");
            }
            duplicates(&mut errors, "slack.channels", &slack.channels);
        }

        if self.registry.is_some() && self.must_reuse.registry.is_some() {
            errors.push(
                "mustReuse.registry",
                "is the older form of registry: name the registry under registry alone",
            );
        }

        if let Some(size) = self.database_volume.as_ref().and_then(|v| v.size.as_ref())
            && let Some(problem) = DatabaseVolume::size_problem(size)
        {
            errors.push("databaseVolume.size", problem);
        }

        errors.into_vec()
    }
}

fn duplicates<T: Ord + fmt::Debug>(errors: &mut Errors, field: &str, items: &[T]) {
    let mut seen = BTreeSet::new();
    for (i, item) in items.iter().enumerate() {
        if !seen.insert(item) {
            errors.push(
                format!("{field}[{i}]"),
                format!("{item:?} appears more than once"),
            );
        }
    }
}
