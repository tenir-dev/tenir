// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The pack file, `packs/<name>/pack.yaml`: a name, a pin and requirements.
//!
//! ```yaml
//! kind: Pack
//! name: ax
//! pin: { commit: 68877621f9e2, needs: { agent-substrate: v1.0.x } }
//! requires:
//!   - id: default-storage-class
//!     source: "AX 68877621f9e2, docs/installation.md, Prerequisites"
//!     check: defaultStorageClass
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use tenir_record::layout::Tree;
use tenir_record::name::Name;
use tenir_record::parse::{Errors, FieldError, Validate};
use tenir_record::patch::PatchOp;
use tenir_record::platform::{Component, Phase};
use tenir_record::values::{ImageRef, Quantity};
use tenir_record::{ChangeClass, UndoKind};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Pack {
    pub kind: PackKind,
    pub name: Name,
    pub pin: Pin,
    /// The images the pack installs, each pinned by digest.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub images: BTreeMap<String, ImageRef>,
    #[serde(default)]
    pub requires: Vec<Requirement>,
    #[serde(default)]
    pub parameters: Vec<Parameter>,
    #[serde(default)]
    pub moves: Moves,
    #[serde(default)]
    pub steps: Steps,
    /// The platform checks for the component, which its steps name.
    #[serde(default)]
    pub checks: Vec<PlatformCheck>,
    /// How a run recognises the end of a task's command in its log, for the AX pack.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_record: Option<ExitRecord>,
    /// The component whose upgrade rolls this pack's pods, at its step that
    /// rolls pools: its pod templates carry the release they last rolled for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rolls_with: Option<String>,
    /// Changes the renderer makes to the component's own objects once it has
    /// rendered them, such as a setting in an object of a file under
    /// `upstream/`, which is taken as it is.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub patches: Vec<PackPatch>,
    /// Packs whose objects come before this pack's when the platform has
    /// them, as a needed pack's do, though this pack does not need them:
    /// they count in its sync wave and in nothing else.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<Name>,
    /// The kinds that the pack's Jobs define on the cluster, as
    /// `<group>/<kind>`. An object of such a kind can come before its
    /// definition exists, so the GitOps engine is told not to refuse it then.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub defines: Vec<String>,
    /// The generated tree that holds the component's files, and so the GitOps
    /// engine's application that applies them.
    #[serde(default, skip_serializing_if = "PackTree::is_system")]
    pub tree: PackTree,
}

/// The generated trees that hold components.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PackTree {
    /// `system/`, which everything on the platform waits for.
    #[default]
    System,
    /// `serving/`, for what only models need.
    Serving,
}

impl PackTree {
    fn is_system(&self) -> bool {
        *self == Self::System
    }
}

impl From<PackTree> for Tree {
    fn from(tree: PackTree) -> Self {
        match tree {
            PackTree::System => Tree::System,
            PackTree::Serving => Tree::Serving,
        }
    }
}

impl Pack {
    /// Where the record holds the files of `component`, an install of this
    /// pack: a folder, with the `/` it ends with.
    pub fn folder(&self, cluster: &Name, component: &Name) -> String {
        format!(
            "platform/{cluster}/{}/{component}/",
            Tree::from(self.tree).dir()
        )
    }

    /// Whether `component`'s files are gone while its removal is under way.
    /// Those of `serving/` go with the removal's first step, so that the
    /// removal ends only once the GitOps engine has deleted what they
    /// brought. Others go once the removal has ended, since its Jobs need
    /// them.
    pub fn leaves_first(&self, component: &Component) -> bool {
        self.tree == PackTree::Serving
            && component
                .change
                .as_ref()
                .is_some_and(|change| change.phase == Phase::Remove)
    }
}

/// A change the pack makes to one of its own rendered objects: JSON Patch
/// operations, as a local patch's.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackPatch {
    /// The object, `<kind>/<name>`, among the component's own files.
    pub target: String,
    /// The operations, applied in order. Text in a value is a template, and
    /// sees what the pack's templates see.
    pub patch: Vec<PatchOp>,
}

impl PackPatch {
    /// The target's kind and name, or `None` when it has the wrong shape.
    pub fn target(&self) -> Option<(&str, &str)> {
        let (kind, name) = self.target.split_once('/')?;
        (!kind.trim().is_empty() && !name.trim().is_empty() && !name.contains('/'))
            .then_some((kind, name))
    }
}

/// A class with the undo kind that goes with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClassUndo {
    pub class: ChangeClass,
    pub undo: UndoKind,
}

/// How a move between two versions of the component is classed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Moves {
    /// A release tag moving inside one minor release, such as `v1.0.0` to `v1.0.1`.
    #[serde(default = "Moves::patch_default")]
    pub patch: ClassUndo,
    /// Any other move, every move between commits included.
    #[serde(default = "Moves::other_default")]
    pub other: ClassUndo,
}

impl Moves {
    fn patch_default() -> ClassUndo {
        ClassUndo {
            class: ChangeClass::PlatformPatch,
            undo: UndoKind::Revert,
        }
    }

    fn other_default() -> ClassUndo {
        ClassUndo {
            class: ChangeClass::PlatformUpgrade,
            undo: UndoKind::Restore,
        }
    }

    /// The rule for a move from one version to another.
    pub fn of(&self, from: &str, to: &str) -> ClassUndo {
        match (minor_release(from), minor_release(to)) {
            (Some(a), Some(b)) if a == b => self.patch,
            _ => self.other,
        }
    }
}

impl Default for Moves {
    fn default() -> Self {
        Self {
            patch: Self::patch_default(),
            other: Self::other_default(),
        }
    }
}

/// The major and minor numbers of a release tag `vX.Y.Z`, or `None` for anything else.
fn minor_release(version: &str) -> Option<(u64, u64)> {
    let mut parts = version.strip_prefix('v')?.split('.');
    let number = |part: Option<&str>| -> Option<u64> {
        part.filter(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))?
            .parse()
            .ok()
    };
    let (major, minor, _patch) = (
        number(parts.next())?,
        number(parts.next())?,
        number(parts.next())?,
    );
    parts.next().is_none().then_some((major, minor))
}

/// A value the pack's templates use.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Parameter {
    pub name: String,
    /// Where the value comes from, such as `cluster.defaultStorageClass` or `charter.registry`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// What its value must be, beyond writing no YAML: a map of settings or
    /// of environment variables, which a template writes key by key, or a
    /// name. The renderer refuses any other value, so that the gate judges
    /// what the cluster gets. Without it, text, a number or a flag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shape: Option<Shape>,
    /// The class of changing it, and how a change is undone. Every parameter
    /// has one: a pack without it does not load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<ClassUndo>,
}

/// What a parameter's value must be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Shape {
    /// A map of Agent Substrate's storage settings by their installer
    /// names: `storage.<name>` or `gcp.projectID`, and no other setting.
    StorageSettings,
    /// A map of environment variables by name, of which none looks like a
    /// credential or changes how programs load: those belong elsewhere.
    Environment,
    /// A Kubernetes object's name, such as a Secret's, or empty.
    Name,
}

impl Shape {
    /// Whether the value is a map, empty by default.
    pub fn is_map(self) -> bool {
        matches!(self, Self::StorageSettings | Self::Environment)
    }
}

/// The pack's steps for each kind of change, in upstream's order.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Steps {
    #[serde(default)]
    pub install: Vec<Step>,
    #[serde(default)]
    pub upgrade: Vec<Step>,
    #[serde(default)]
    pub remove: Vec<Step>,
}

/// One pull request of a change.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Step {
    pub id: Name,
    pub class: ChangeClass,
    pub undo: UndoKind,
    /// The templates under `packs/<name>/templates/` that it renders, and the
    /// files under `upstream/` that it takes as they are.
    #[serde(default)]
    pub renders: Vec<String>,
    /// The namespace of its objects that name none and are not cluster-wide,
    /// as upstream manifests that expect `kubectl apply -n`. Rendered like a
    /// template.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// The ids of the pack's checks that prove it.
    #[serde(default)]
    pub checks: Vec<Name>,
    /// What the keeper does itself for this step, besides applying what it
    /// renders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<Action>,
    /// Only a move to a new minor release takes this step, such as a backup
    /// before a schema can change.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub minor_only: bool,
    /// The release the component is at renders this step, with the change's
    /// parameters: a release cannot render another's templates, so the step
    /// that moves a release's own image is rendered by the one it leaves.
    #[serde(default)]
    pub by_current: bool,
}

/// What the keeper does itself in an upgrade step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Action {
    /// Suspends the workloads' schedules and waits for running runs.
    PauseRuns,
    /// Wraps every workload's image again with the new runner.
    WrapImages,
    /// Applies AX's objects again.
    ApplyObjects,
    /// Runs every workload's scenarios on the new templates.
    ProveWorkloads,
    /// Moves every workload to its new template, and resumes the schedules.
    SwitchTemplates,
    /// Removes what the old version left.
    RemoveOld,
    /// Backs up the database before its schema can change.
    BackupDatabase,
    /// Moves every worker pool to the release's worker image.
    RollPools,
}

/// A platform check, by kind.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct PlatformCheck {
    pub id: Name,
    /// The check is asked only when this, filled in like a template, is not
    /// empty: a check of what only a platform with agents has (the keeper's
    /// viewer role, a team's atespace) renders `{{ params.globalViewers }}`
    /// here, so that a platform with tasks alone asks nothing new.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
    pub check: PlatformCheckKind,
}

impl PlatformCheck {
    /// Whether the check is asked at all: it has no `when`, or its `when`
    /// is not empty once filled in.
    pub fn asked(&self) -> bool {
        self.when.as_deref().is_none_or(|w| !w.trim().is_empty())
    }
}

impl PlatformCheckKind {
    /// Whether the kind looks at what only a platform with agents has: the
    /// router's list with the door on it, the policies that the keeper's
    /// viewer role reads, the issuer the door asks, the egress trust the
    /// door's certificate needs. A pack's check of such a kind carries a
    /// `when`, so that a platform with tasks alone asks nothing new.
    pub fn only_with_agents(&self) -> bool {
        matches!(
            self,
            Self::ArgumentList { .. }
                | Self::AccessPolicies { .. }
                | Self::IssuerKeys { .. }
                | Self::BundleMerged { .. }
        )
    }
}

/// A Job, by its namespace and name.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct JobRef {
    pub namespace: String,
    pub name: String,
}

/// A role of an access policy and the principals it names, as Agent
/// Substrate writes them (`user:system:serviceaccount:ns:name`), separated
/// by commas.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct PolicyBinding {
    pub role: String,
    pub members: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub enum PlatformCheckKind {
    /// A workload has all its replicas ready.
    Ready {
        kind: WorkloadKind,
        namespace: String,
        name: String,
    },
    /// These custom resource definitions exist.
    Crds(Vec<String>),
    /// A signer publishes a trust bundle.
    TrustBundles { signer: String },
    /// A service answers 200 on a path.
    Http {
        namespace: String,
        service: String,
        port: u16,
        path: String,
    },
    /// Every pod behind a service's port holds the version a ConfigMap
    /// names, where the version is the ConfigMap's `key` as the cluster has
    /// it, without the whitespace around it. Each pod is asked at its own
    /// address, and holds the version when it answers 200 on
    /// `<path><version>` and its answer on `loaded` names the version for
    /// both of Envoy's readouts of the files it applied whole, its listeners
    /// and its clusters. The door's status listener answers so only when its
    /// Envoy holds the door's listeners, clusters and routes of that version,
    /// a listener or a cluster that Envoy refused alone included.
    RoutesHeld {
        namespace: String,
        service: String,
        port: u16,
        path: String,
        /// The path that answers Envoy's readouts
        /// `listener_manager.lds.version_text` and
        /// `cluster_manager.cds.version_text`, as `<readout>: "<version>"`.
        loaded: String,
        /// Whether the readout of the clusters alone is asked. A door whose
        /// listeners are in its bootstrap file has them from its start, so
        /// no version of them moves with the routes.
        #[serde(
            rename = "clustersOnly",
            default,
            skip_serializing_if = "std::ops::Not::not"
        )]
        clusters_only: bool,
        #[serde(rename = "configMap")]
        config_map: String,
        key: String,
    },
    /// A Job has completed.
    JobComplete { namespace: String, name: String },
    /// Every worker pool that Tenir rolls runs its new workers, and no old one.
    PoolsRolled {
        /// What each pool's template says it rolled for, as `rollsWith`
        /// writes it: the pack and its release.
        to: String,
    },
    /// A container of a Deployment holds SIGTERM back with a native `preStop`
    /// sleep of at least this many seconds, which the workload's own
    /// controller does not apply and the Deployment's field manager owns. An
    /// empty `seconds` asks for no hook, and the platform check says nothing.
    PreStopSleep {
        namespace: String,
        deployment: String,
        container: String,
        seconds: String,
    },
    /// The container of a Deployment lists exactly these values in the one
    /// argument `<flag>=a,b`: none missing, none extra, in any order, in the
    /// Deployment's template and in every pod of the Deployment that has not
    /// ended, a terminating one included, and the Deployment's roll is done
    /// (its generation observed, every replica updated and available, no
    /// old one left). A template that differs fails; pods that still run an
    /// older list, or a roll under way, are not yet a pass (unknown), until
    /// Kubernetes says the roll passed its progress deadline, which fails.
    /// Agent Substrate's installer appends the router's allowed identities
    /// so, as `--ingress-allowed-spiffe-ids=`, to the router's container.
    ArgumentList {
        namespace: String,
        deployment: String,
        container: String,
        flag: String,
        /// Comma-separated.
        values: String,
    },
    /// Agent Substrate's access policies equal the rendered ones: the
    /// global policy, and the policy of each atespace named in `atespaces`.
    /// Equal means the same roles with the same set of members, in any
    /// order; a role with no member is no role.
    AccessPolicies {
        global: Vec<PolicyBinding>,
        /// Comma-separated atespace names. Each has `atespace`'s bindings,
        /// where `{atespace}` stands for its name.
        atespaces: String,
        atespace: Vec<PolicyBinding>,
        /// The Job that writes the policies and grants the keeper its
        /// viewer role. Once it has completed, the API refusing the keeper
        /// a read means that grant is missing, which fails the check; before,
        /// the check is unknown.
        #[serde(rename = "grantedBy")]
        granted_by: JobRef,
    },
    /// A service answers a GET over TLS with a JSON Web Key Set that holds
    /// at least one key, an object with a `kty`, verified with Agent
    /// Substrate's own trust bundle for its `servicedns` certificates alone.
    IssuerKeys {
        namespace: String,
        service: String,
        port: u16,
        path: String,
    },
    /// Every pod of a selector merged a signer's live trust bundle after the
    /// bundle's trust anchors last changed: the init container
    /// `init_container` of each ran to its end after that. A pod that merges
    /// the bundle once, at its start, trusts an older one once the signer's
    /// authority is rotated. The check detects that and names the pod; it
    /// restarts nothing. Pods that ended (evicted or finished) are left out;
    /// one still in its init container past a limit fails, named.
    BundleMerged {
        namespace: String,
        /// A label selector, such as `app=atenet-egress`.
        selector: String,
        #[serde(rename = "initContainer")]
        init_container: String,
        signer: String,
    },
    /// The pods of a namespace are not stuck unable to pull Tenir's image in
    /// their container `container`, where the service account
    /// `service_account` names a pull Secret: the charter's
    /// `registry.pullSecret`, which the user makes in this namespace and
    /// Tenir does not write. Only `container` is read, the one that runs
    /// Tenir's image: another image's pull is no business of that Secret.
    /// A container whose pull failed is judged by the kubelet's cause. A
    /// refusal of the caller (a `401`, `denied`, `no basic auth
    /// credentials`, …), or a back-off whose cause was never seen, is not a
    /// pass but a wait: the check is unknown, and says which Secret the
    /// charter names, where, and the kubelet's cause. Any other cause (`not
    /// found`, a registry that does not answer) fails the check, and its
    /// words name no Secret as the fix. While the step is not yet applied
    /// and healthy the keeper asks this check too: for a refusal the step
    /// waits on it without its time running; for another cause the time
    /// runs. An account that
    /// names no pull Secret lists no pods: the check reads the account
    /// alone. The kubelet retries the pull, so the check passes by itself
    /// once the pull succeeds. The keeper reads pods and accounts, which it
    /// already reads in every namespace, and no Secret.
    PullSecretMade {
        namespace: String,
        #[serde(rename = "serviceAccount")]
        service_account: String,
        container: String,
    },
    /// A canary task runs a command in a sandbox.
    CanaryTask,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorkloadKind {
    Deployment,
    StatefulSet,
    DaemonSet,
}

/// The runner's log lines that start and end a task's command.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ExitRecord {
    /// The message of the line that starts the command, with its `pid`.
    pub started: String,
    /// The message of the line for an exit with 0.
    pub succeeded: String,
    /// The message of the line for any other exit, with its `exitCode`.
    pub failed: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PackKind {
    Pack,
}

/// What the pack installs: an upstream release or a commit, and the
/// versions of other packs it needs.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Pin {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub needs: BTreeMap<Name, String>,
}

impl Pin {
    /// The release or commit, whichever the pin names.
    pub fn version(&self) -> &str {
        self.release
            .as_deref()
            .or(self.commit.as_deref())
            .unwrap_or_default()
    }
}

/// Whether moving between two versions crosses a minor release: `v1.0.x`
/// to `v1.1.0` does, `v1.0.0` to `v1.0.1` does not. A commit pin always
/// does, since nothing says what it keeps.
pub fn minor_move(from: &str, to: &str) -> bool {
    let minor = |v: &str| {
        let mut parts = v.trim_start_matches('v').split('.');
        match (parts.next(), parts.next(), parts.next()) {
            (Some(major), Some(minor), Some(_)) => Some((major.to_owned(), minor.to_owned())),
            _ => None,
        }
    };
    match (minor(from), minor(to)) {
        (Some(a), Some(b)) => a != b,
        _ => true,
    }
}

impl Pack {
    /// The steps of an upgrade from `from` to this pack's pin: a move
    /// within one minor release leaves out the steps only a minor release
    /// takes.
    pub fn upgrade_steps(&self, from: &str) -> Vec<&Step> {
        let minor = minor_move(from, self.pin.version());
        self.steps
            .upgrade
            .iter()
            .filter(|s| minor || !s.minor_only)
            .collect()
    }
}

/// One thing the cluster must offer, where upstream says so, and how to check it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Requirement {
    pub id: Name,
    /// Where upstream's documentation states the requirement.
    pub source: String,
    pub check: Check,
    /// For `defaultStorageClass`: the volume the pack claims from that
    /// class. A cloud's disk quota must allow it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claims: Option<Claims>,
}

/// The volume a `defaultStorageClass` requirement claims: a size, such as
/// `10Gi`, or the parameters that set its size and its StorageClass.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Claims {
    Size(Quantity),
    Parameters(ClaimParameters),
}

/// The parameters that set a claimed volume.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ClaimParameters {
    /// The parameter that holds the volume's size. Its default is a size.
    pub size_parameter: String,
    /// The parameter that names the volume's StorageClass, empty for the
    /// cluster's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_class_parameter: Option<String>,
}

/// A claimed volume, with its parameters' values filled in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claim {
    pub size: String,
    /// The StorageClass it is claimed from, or `None` for the default.
    pub storage_class: Option<String>,
    /// Whether the pack's parameters set it, so that another size or
    /// StorageClass can be chosen. A claim of a plain size is fixed.
    pub from_parameters: bool,
}

impl Claims {
    /// The volume claimed, with `value` for each parameter that has one and
    /// the pack's default for the rest. An empty StorageClass is the default.
    pub fn claim(&self, pack: &Pack, value: impl Fn(&str) -> Option<String>) -> Claim {
        let of = |name: &str| {
            value(name).or_else(|| {
                pack.parameters
                    .iter()
                    .find(|p| p.name == name)
                    .and_then(|p| p.default.clone())
            })
        };
        match self {
            Claims::Size(size) => Claim {
                size: size.as_str().to_owned(),
                storage_class: None,
                from_parameters: false,
            },
            Claims::Parameters(parameters) => Claim {
                size: of(&parameters.size_parameter).unwrap_or_default(),
                storage_class: parameters
                    .storage_class_parameter
                    .as_deref()
                    .and_then(of)
                    .filter(|class| !class.is_empty()),
                from_parameters: true,
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub enum Check {
    /// The server's Kubernetes minor release lies in the range.
    Kubernetes {
        min: MinorVersion,
        max: MinorVersion,
    },
    /// The API server serves these resources of one group, in any version.
    ApiResources {
        group: String,
        resources: Vec<String>,
    },
    /// Feature gates, which the API does not show.
    FeatureGates(Vec<String>),
    /// Every node has the same architecture, one of these.
    NodeArchitecture(Vec<Architecture>),
    /// Every node runs at least this kernel, or a backport in an older series.
    Kernel {
        min: KernelVersion,
        #[serde(default)]
        backports: Vec<KernelVersion>,
    },
    /// Every node's kernel counts memory pressure (PSI), which the API does
    /// not show.
    MemoryPressure,
    /// A StorageClass is marked as the default.
    DefaultStorageClass,
    /// The nodes have this much allocatable CPU and memory left over: what
    /// the pack's own pods request, summed. Beside the sum, the largest of
    /// those pods, which one node must have free on its own.
    Room {
        cpu: Quantity,
        memory: Quantity,
        #[serde(
            default,
            rename = "largestPod",
            skip_serializing_if = "Option::is_none"
        )]
        largest_pod: Option<LargestPod>,
    },
    /// The workers can pull from the charter's registry.
    Registry,
    /// The installer has somewhere to keep snapshots.
    SnapshotStorage,
}

/// The largest of a pack's pods, of those its `room` sums: the one that asks
/// the most, by its name in the pack's or upstream's manifests.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LargestPod {
    pub name: String,
    pub cpu: Quantity,
    pub memory: Quantity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Architecture {
    Amd64,
    Arm64,
}

impl Architecture {
    pub fn as_str(self) -> &'static str {
        match self {
            Architecture::Amd64 => "amd64",
            Architecture::Arm64 => "arm64",
        }
    }
}

/// A Kubernetes minor release, such as `1.36`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct MinorVersion {
    pub major: u32,
    pub minor: u32,
}

impl MinorVersion {
    pub fn parse(text: &str) -> Result<Self, String> {
        let not = || format!("{text:?} is not a minor release such as 1.36");
        let (major, minor) = text.split_once('.').ok_or_else(not)?;
        Ok(Self {
            major: major.parse().map_err(|_| not())?,
            minor: minor.parse().map_err(|_| not())?,
        })
    }
}

impl fmt::Display for MinorVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

impl TryFrom<String> for MinorVersion {
    type Error = String;
    fn try_from(text: String) -> Result<Self, String> {
        Self::parse(&text)
    }
}

impl From<MinorVersion> for String {
    fn from(version: MinorVersion) -> String {
        version.to_string()
    }
}

/// A Linux kernel release: its numbers and whatever a vendor appended, as in
/// `6.6.23`, `7.0.12-linuxkit` or `5.15.0-1050-gke`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct KernelVersion {
    pub numbers: (u32, u32, u32),
    /// What follows the numbers, such as `-1050-gke` or `+`. Empty for a mainline release.
    pub suffix: String,
}

impl KernelVersion {
    pub fn parse(text: &str) -> Result<Self, String> {
        let not = || format!("{text:?} is not a kernel release such as 6.7 or 6.6.23");
        let end = text
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(text.len());
        let (numbers, suffix) = text.split_at(end);
        let parts: Vec<&str> = numbers.trim_end_matches('.').split('.').collect();
        if parts.len() < 2 || parts.len() > 3 || parts.iter().any(|p| p.is_empty()) {
            return Err(not());
        }
        let number = |i: usize| -> Result<u32, String> {
            parts.get(i).map_or(Ok(0), |p| p.parse().map_err(|_| not()))
        };
        Ok(Self {
            numbers: (number(0)?, number(1)?, number(2)?),
            suffix: suffix.to_owned(),
        })
    }
}

impl fmt::Display for KernelVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (major, minor, patch) = self.numbers;
        write!(f, "{major}.{minor}.{patch}{}", self.suffix)
    }
}

impl TryFrom<String> for KernelVersion {
    type Error = String;
    fn try_from(text: String) -> Result<Self, String> {
        Self::parse(&text)
    }
}

impl From<KernelVersion> for String {
    fn from(version: KernelVersion) -> String {
        version.to_string()
    }
}

impl Validate for Pack {
    fn validate(&self) -> Vec<FieldError> {
        let mut errors = Errors::default();
        match (&self.pin.release, &self.pin.commit) {
            (Some(_), Some(_)) => errors.push("pin", "names both a release and a commit"),
            (None, None) => errors.push("pin", "names neither a release nor a commit"),
            (None, Some(commit)) => {
                if !(7..=40).contains(&commit.len())
                    || !commit.chars().all(|c| c.is_ascii_hexdigit())
                {
                    errors.push(
                        "pin.commit",
                        format!("{commit:?} is not a commit of 7 to 40 hex digits"),
                    );
                }
            }
            (Some(release), None) => {
                if release.trim().is_empty() {
                    errors.push("pin.release", "is empty");
                }
            }
        }
        for (pack, range) in &self.pin.needs {
            if pack == &self.name {
                errors.push(format!("pin.needs.{pack}"), "a pack cannot need itself");
            }
            if range.trim().is_empty() {
                errors.push(format!("pin.needs.{pack}"), "is empty");
            }
        }
        for (i, pack) in self.after.iter().enumerate() {
            if pack == &self.name {
                errors.push(format!("after[{i}]"), "a pack cannot come after itself");
            } else if self.pin.needs.contains_key(pack) {
                errors.push(
                    format!("after[{i}]"),
                    format!("{pack} is needed already, and comes before it"),
                );
            }
        }
        for (i, kind) in self.defines.iter().enumerate() {
            let parts: Vec<&str> = kind.split('/').collect();
            if parts.len() != 2 || parts.iter().any(|p| p.trim().is_empty()) {
                errors.push(
                    format!("defines[{i}]"),
                    format!("{kind:?} is not <group>/<kind>, as ate.dev/WorkerPool"),
                );
            }
        }
        let mut ids = BTreeSet::new();
        for (i, requirement) in self.requires.iter().enumerate() {
            let at = format!("requires[{i}]");
            if !ids.insert(requirement.id.as_str()) {
                errors.push(
                    format!("{at}.id"),
                    format!("{} is listed twice", requirement.id),
                );
            }
            if requirement.source.trim().is_empty() {
                errors.push(
                    format!("{at}.source"),
                    "is empty: name where upstream states it",
                );
            }
            check_errors(&requirement.check, &format!("{at}.check"), &mut errors);
            if let Some(Claims::Parameters(claims)) = &requirement.claims {
                claim_errors(self, claims, &format!("{at}.claims"), &mut errors);
            }
        }
        for (name, image) in &self.images {
            if image.digest().is_none() {
                errors.push(
                    format!("images.{name}"),
                    format!("{image} is not pinned by digest"),
                );
            }
        }
        let mut parameters = BTreeSet::new();
        for (i, parameter) in self.parameters.iter().enumerate() {
            if parameter.name.trim().is_empty() {
                errors.push(format!("parameters[{i}].name"), "is empty");
            } else if !parameters.insert(parameter.name.as_str()) {
                errors.push(
                    format!("parameters[{i}].name"),
                    format!("{} is listed twice", parameter.name),
                );
            }
            if parameter.shape.is_some_and(Shape::is_map) && parameter.default.is_some() {
                errors.push(
                    format!("parameters[{i}].default"),
                    "a map parameter is empty by default and has no default of its own",
                );
            }
            if parameter.shape == Some(Shape::Name)
                && let Some(default) = parameter.default.as_deref()
                && !default.is_empty()
                && tenir_record::Name::new(default).is_err()
            {
                errors.push(
                    format!("parameters[{i}].default"),
                    format!("{default} is not a name"),
                );
            }
            if parameter.change.is_none() {
                errors.push(
                    format!("parameters[{i}].change"),
                    "is missing: every parameter names the class of changing it, so that the gate knows who may",
                );
            }
        }
        let mut checks = BTreeSet::new();
        for (i, check) in self.checks.iter().enumerate() {
            if !checks.insert(check.id.as_str()) {
                errors.push(
                    format!("checks[{i}].id"),
                    format!("{} is listed twice", check.id),
                );
            }
            if check.check.only_with_agents() && check.when.is_none() {
                errors.push(
                    format!("checks[{i}].when"),
                    "is missing: this kind of check looks at what only a platform with agents has, so it names the condition that asks it there alone",
                );
            }
        }
        for (phase, steps) in [
            ("install", &self.steps.install),
            ("upgrade", &self.steps.upgrade),
            ("remove", &self.steps.remove),
        ] {
            let mut ids = BTreeSet::new();
            for (i, step) in steps.iter().enumerate() {
                let at = format!("steps.{phase}[{i}]");
                if !ids.insert(step.id.as_str()) {
                    errors.push(format!("{at}.id"), format!("{} is listed twice", step.id));
                }
                for check in &step.checks {
                    if !checks.contains(check.as_str()) {
                        errors.push(
                            format!("{at}.checks"),
                            format!("{check} is not one of the pack's checks"),
                        );
                    }
                }
                for template in &step.renders {
                    if template.trim().is_empty()
                        || template.contains("..")
                        || template.starts_with('/')
                    {
                        errors.push(
                            format!("{at}.renders"),
                            format!("{template:?} is not a template under templates/"),
                        );
                    }
                }
            }
        }
        for (i, patch) in self.patches.iter().enumerate() {
            if patch.target().is_none() {
                errors.push(
                    format!("patches[{i}].target"),
                    format!("{:?} is not <kind>/<name>", patch.target),
                );
            }
            if patch.patch.is_empty() {
                errors.push(format!("patches[{i}].patch"), "holds no operation");
            }
        }
        errors.into_vec()
    }
}

/// A claim's parameters are the pack's, and the size's default is a size.
fn claim_errors(pack: &Pack, claims: &ClaimParameters, at: &str, errors: &mut Errors) {
    let parameter = |name: &str| pack.parameters.iter().find(|p| p.name == name);
    match parameter(&claims.size_parameter) {
        None => errors.push(
            format!("{at}.sizeParameter"),
            format!(
                "{} is not one of the pack's parameters",
                claims.size_parameter
            ),
        ),
        Some(found) => {
            if let Err(e) = Quantity::parse(found.default.as_deref().unwrap_or_default()) {
                errors.push(
                    format!("{at}.sizeParameter"),
                    format!("the default of {}: {e}", claims.size_parameter),
                );
            }
        }
    }
    if let Some(class) = &claims.storage_class_parameter
        && parameter(class).is_none()
    {
        errors.push(
            format!("{at}.storageClassParameter"),
            format!("{class} is not one of the pack's parameters"),
        );
    }
}

fn check_errors(check: &Check, at: &str, errors: &mut Errors) {
    match check {
        Check::Kubernetes { min, max } if min > max => {
            errors.push(
                format!("{at}.kubernetes"),
                format!("min {min} is above max {max}"),
            );
        }
        Check::ApiResources { group, resources } => {
            if group.trim().is_empty() {
                errors.push(format!("{at}.apiResources.group"), "is empty");
            }
            if resources.is_empty() {
                errors.push(format!("{at}.apiResources.resources"), "lists no resource");
            }
        }
        Check::FeatureGates(gates) if gates.is_empty() => {
            errors.push(format!("{at}.featureGates"), "lists no feature gate");
        }
        Check::NodeArchitecture(architectures) if architectures.is_empty() => {
            errors.push(format!("{at}.nodeArchitecture"), "lists no architecture");
        }
        Check::Kernel { min, backports } => {
            for (i, backport) in backports.iter().enumerate() {
                if backport.numbers >= min.numbers {
                    errors.push(
                        format!("{at}.kernel.backports[{i}]"),
                        format!("{backport} is not older than min {min}"),
                    );
                }
            }
        }
        Check::Room {
            cpu,
            memory,
            largest_pod,
        } => {
            if cpu.millis() == 0 {
                errors.push(format!("{at}.room.cpu"), "is zero");
            }
            if memory.millis() == 0 {
                errors.push(format!("{at}.room.memory"), "is zero");
            }
            if let Some(pod) = largest_pod {
                if pod.name.is_empty() {
                    errors.push(format!("{at}.room.largestPod.name"), "is empty");
                }
                if pod.cpu.millis() > cpu.millis() || pod.memory.millis() > memory.millis() {
                    errors.push(
                        format!("{at}.room.largestPod"),
                        "asks more than the room it is part of",
                    );
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use tenir_record::from_yaml;

    use super::*;

    fn errors(text: &str) -> Vec<String> {
        match from_yaml::<Pack>(text) {
            Ok(_) => Vec::new(),
            Err(errors) => errors.iter().map(ToString::to_string).collect(),
        }
    }

    #[test]
    fn a_minor_release_is_a_minor_move_and_a_patch_is_not() {
        assert!(minor_move("v1.0.0", "v1.1.0"));
        assert!(minor_move("v0.9.3", "v1.0.0"));
        assert!(!minor_move("v1.0.0", "v1.0.1"));
        assert!(minor_move("68877621f9e2", "c6299c34b8fc"));
    }

    #[test]
    fn reads_a_pack() {
        let pack: Pack = from_yaml(
            "kind: Pack\nname: ax\npin: { commit: 68877621f9e2, needs: { agent-substrate: v1.0.x } }\n\
             requires:\n  - { id: default-storage-class, source: \"AX docs\", check: defaultStorageClass, claims: 10Gi }\n  \
             - { id: kernel, source: \"imagecache README\", check: { kernel: { min: \"6.7\", backports: [\"6.6.23\"] } } }\n",
        )
        .expect("a valid pack");
        assert_eq!(pack.pin.version(), "68877621f9e2");
        assert!(matches!(pack.requires[0].check, Check::DefaultStorageClass));
        assert!(
            matches!(&pack.requires[0].claims, Some(Claims::Size(size)) if size.as_str() == "10Gi")
        );
        assert!(pack.requires[1].claims.is_none());
        assert!(
            matches!(&pack.requires[1].check, Check::Kernel { min, .. } if min.numbers == (6, 7, 0))
        );
    }

    #[test]
    fn the_pin_names_a_release_or_a_commit() {
        assert_eq!(
            errors("kind: Pack\nname: ax\npin: {}\n"),
            ["pin: names neither a release nor a commit"]
        );
        assert_eq!(
            errors("kind: Pack\nname: ax\npin: { release: v1.0.0, commit: 68877621f9e2 }\n"),
            ["pin: names both a release and a commit"]
        );
        assert_eq!(
            errors("kind: Pack\nname: ax\npin: { commit: main }\n"),
            ["pin.commit: \"main\" is not a commit of 7 to 40 hex digits"]
        );
    }

    #[test]
    fn a_patch_names_a_kind_and_an_object_and_holds_an_operation() {
        let pack: Pack = from_yaml(
            "kind: Pack\nname: argo-cd\npin: { release: v3.6.1 }\npatches:\n  \
             - { target: ConfigMap/argocd-cm, patch: [{ op: add, path: /data, value: { a: \"{{ params.a }}\" } }] }\n",
        )
        .expect("a valid pack");
        assert_eq!(pack.patches[0].target(), Some(("ConfigMap", "argocd-cm")));
        assert_eq!(
            errors(
                "kind: Pack\nname: argo-cd\npin: { release: v3.6.1 }\npatches:\n  \
                 - { target: argocd-cm, patch: [] }\n  - { target: ConfigMap/argo/cm, patch: [{ op: remove, path: /data }] }\n"
            ),
            [
                "patches[0].target: \"argocd-cm\" is not <kind>/<name>",
                "patches[0].patch: holds no operation",
                "patches[1].target: \"ConfigMap/argo/cm\" is not <kind>/<name>",
            ]
        );
    }

    #[test]
    fn requirements_have_unique_ids_and_a_source() {
        let found = errors(
            "kind: Pack\nname: ax\npin: { release: v1 }\nrequires:\n  \
             - { id: registry, source: \"x\", check: registry }\n  - { id: registry, source: \" \", check: registry }\n",
        );
        assert_eq!(
            found,
            [
                "requires[1].id: registry is listed twice",
                "requires[1].source: is empty: name where upstream states it",
            ]
        );
    }

    #[test]
    fn a_claim_follows_its_parameters() {
        let text = "kind: Pack\nname: agent-substrate\npin: { release: v1 }\nrequires:\n  \
             - { id: volume, source: s, check: defaultStorageClass, claims: { sizeParameter: size, storageClassParameter: class } }\n\
             parameters:\n  - { name: size, default: 500Gi, change: { class: platform-upgrade, undo: revert } }\n  \
             - { name: class, default: \"\", change: { class: platform-upgrade, undo: revert } }\n";
        let pack: Pack = from_yaml(text).expect("a valid pack");
        let claims = pack.requires[0].claims.as_ref().unwrap();
        let claim = |values: &[(&str, &str)]| {
            claims.claim(&pack, |name| {
                values
                    .iter()
                    .find(|(n, _)| *n == name)
                    .map(|(_, v)| (*v).to_owned())
            })
        };
        assert_eq!(
            claim(&[]),
            Claim {
                size: "500Gi".into(),
                storage_class: None,
                from_parameters: true
            },
            "the defaults, and an empty class is the default class"
        );
        assert_eq!(
            claim(&[("size", "100Gi"), ("class", "standard")]),
            Claim {
                size: "100Gi".into(),
                storage_class: Some("standard".into()),
                from_parameters: true
            }
        );
        assert_eq!(
            errors(
                &text
                    .replace("sizeParameter: size", "sizeParameter: noSuchSize")
                    .replace(
                        "storageClassParameter: class",
                        "storageClassParameter: noSuchClass"
                    )
            ),
            [
                "requires[0].claims.sizeParameter: noSuchSize is not one of the pack's parameters",
                "requires[0].claims.storageClassParameter: noSuchClass is not one of the pack's parameters",
            ]
        );
        assert_eq!(
            errors(&text.replace("default: 500Gi", "default: big")),
            [
                "requires[0].claims.sizeParameter: the default of size: \"big\" is not a quantity such as 4, 500m or 8Gi"
            ]
        );
    }

    #[test]
    fn checks_are_meaningful() {
        let found = errors(
            "kind: Pack\nname: agent-substrate\npin: { release: v1.0.0 }\nrequires:\n  \
             - { id: kube, source: s, check: { kubernetes: { min: \"1.37\", max: \"1.36\" } } }\n  \
             - { id: arch, source: s, check: { nodeArchitecture: [] } }\n  \
             - { id: kernel, source: s, check: { kernel: { min: \"6.7\", backports: [\"6.8\"] } } }\n",
        );
        assert_eq!(
            found,
            [
                "requires[0].check.kubernetes: min 1.37 is above max 1.36",
                "requires[1].check.nodeArchitecture: lists no architecture",
                "requires[2].check.kernel.backports[0]: 6.8.0 is not older than min 6.7.0",
            ]
        );
    }

    #[test]
    fn an_unknown_check_is_refused_with_its_path() {
        let found = errors(
            "kind: Pack\nname: ax\npin: { release: v1 }\nrequires:\n  - { id: x, source: s, check: gpu }\n",
        );
        assert_eq!(found.len(), 1);
        assert!(
            found[0].starts_with("requires[0].check: unknown variant `gpu`"),
            "{found:?}"
        );
    }

    #[test]
    fn steps_name_the_pack_s_checks_and_images_carry_a_digest() {
        let found = errors(
            "kind: Pack\nname: ax\npin: { release: v1 }\n\
             images: { server: \"example.test/ax:v1\" }\n\
             parameters: [{ name: size, change: { class: allocation, undo: revert } }, \
             { name: size, change: { class: allocation, undo: revert } }]\n\
             checks: [{ id: up, check: canaryTask }]\n\
             steps:\n  install:\n    \
             - { id: server, class: platform-install, undo: revert, renders: [../x.yaml], checks: [up, down] }\n    \
             - { id: server, class: platform-install, undo: revert }\n",
        );
        assert_eq!(
            found,
            [
                "images.server: example.test/ax:v1 is not pinned by digest",
                "parameters[1].name: size is listed twice",
                "steps.install[0].checks: down is not one of the pack's checks",
                "steps.install[0].renders: \"../x.yaml\" is not a template under templates/",
                "steps.install[1].id: server is listed twice",
            ]
        );
    }

    #[test]
    fn a_move_inside_one_minor_release_is_a_patch() {
        let moves = Moves::default();
        let class = |from, to| moves.of(from, to).class;
        assert_eq!(class("v1.0.0", "v1.0.9"), ChangeClass::PlatformPatch);
        assert_eq!(class("v1.0.3", "v1.0.0"), ChangeClass::PlatformPatch);
        assert_eq!(class("v1.0.3", "v1.1.0"), ChangeClass::PlatformUpgrade);
        assert_eq!(class("v1.0.0", "v1.0.1-rc.1"), ChangeClass::PlatformUpgrade);
        assert_eq!(class("1.0.0", "1.0.1"), ChangeClass::PlatformUpgrade);
        assert_eq!(
            class("68877621f9e2", "1a2b3c4d5e6f"),
            ChangeClass::PlatformUpgrade
        );
        assert_eq!(moves.of("v1.0.0", "v1.0.1").undo, UndoKind::Revert);
        assert_eq!(moves.of("v1.0.0", "v2.0.0").undo, UndoKind::Restore);
    }

    #[test]
    fn kernel_versions_keep_the_vendor_suffix() {
        let parsed = |text: &str| KernelVersion::parse(text).expect(text);
        assert_eq!(parsed("6.6.23").numbers, (6, 6, 23));
        assert_eq!(parsed("6.7").numbers, (6, 7, 0));
        assert_eq!(parsed("7.0.12-linuxkit").suffix, "-linuxkit");
        assert_eq!(parsed("6.1.112+").suffix, "+");
        assert_eq!(parsed("5.15.0-1050-gke").numbers, (5, 15, 0));
        assert!(KernelVersion::parse("linux").is_err());
        assert!(KernelVersion::parse("6").is_err());
    }

    /// A check that looks at what only a platform with agents has names
    /// the condition that asks it, so that a platform with tasks alone asks
    /// nothing new; one that does not is refused. A condition written once,
    /// as a YAML anchor, serves every such check.
    #[test]
    fn a_check_of_what_only_agents_have_names_its_condition() {
        let pack = |checks: &str| {
            format!(
                "kind: Pack\nname: agent-substrate\npin: {{ release: v1.0.1 }}\nchecks:\n{checks}"
            )
        };
        assert_eq!(
            errors(&pack(
                "  - { id: router-identities, check: { argumentList: { namespace: a, deployment: b, container: c, flag: --f, values: x } } }\n  \
                 - { id: issuer-keys, check: { issuerKeys: { namespace: a, service: idp, port: 443, path: /k } } }\n  \
                 - { id: router, check: { ready: { kind: Deployment, namespace: a, name: b } } }\n"
            )),
            [
                "checks[0].when: is missing: this kind of check looks at what only a platform with agents has, so it names the condition that asks it there alone",
                "checks[1].when: is missing: this kind of check looks at what only a platform with agents has, so it names the condition that asks it there alone",
            ]
        );
        let read: Pack = from_yaml(&pack(
            "  - id: router-identities\n    when: &agents \"{{ params.globalViewers }}\"\n    \
             check: { argumentList: { namespace: a, deployment: b, container: c, flag: --f, values: x } }\n  \
             - id: issuer-keys\n    when: *agents\n    \
             check: { issuerKeys: { namespace: a, service: idp, port: 443, path: /k } }\n",
        ))
        .expect("a valid pack");
        assert!(
            read.checks
                .iter()
                .all(|c| c.when.as_deref() == Some("{{ params.globalViewers }}"))
        );
    }
}
