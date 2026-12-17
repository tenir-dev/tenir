// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A team's session driver, as the renderer puts it into the record:
//! the objects of `tenir session-driver` under
//! `system/tenir-runs-<team>/`, which Argo CD applies. A team has them from
//! its first placed agent to its last.
//!
//! - `session-driver.yaml`: the account, its Role and RoleBinding, the
//!   headless Service, the Deployment of two replicas, a disruption budget
//!   and a network policy.
//! - `session-driver-workers.yaml`: a Role and RoleBinding in the worker
//!   pool's namespace, with which the driver lists the worker pods.
//! - `scenario.yaml`: the team's scenario and trial accounts, and the
//!   guard on the keeper's right to start a trial's Job there.
//! - `keeper-trial.yaml`: that right, applied after its guard.
//! - `namespace.yaml`: the team's runs namespace, for a team that has no task
//!   and so no `runs.yaml`.
//!
//! What the Deployment runs is what the command takes: its arguments and
//! environment are the ones `crates/tenir/src/cmd/session_driver.rs` reads,
//! and a test in `crates/tenir` parses them with the command's own parser.
//! Where the driver needs something the command has no flag for yet,
//! nothing here invents one.

use serde_json::{Map, Value, json};
use tenir_record::Name;
use tenir_record::agent::{SCENARIO_ACCOUNT, TRIAL_ACCOUNT};

use super::door;
use super::workload::runs_namespace;

/// The Deployment, the Service, the account and the Role share this name.
pub const NAME: &str = "session-driver";
/// The label that selects the driver's pods.
pub const POD_LABEL: &str = "app.kubernetes.io/name";
/// The driver's port: gRPC over TLS, for the door alone.
pub const GRPC_PORT: u16 = 9001;
/// The probes' port, plain HTTP, for the kubelet alone.
pub const PROBES_PORT: u16 = 8080;
/// How many replicas a team's driver has: one leads, one waits.
pub const REPLICAS: u32 = 2;
/// How long a new replica is ready before an old one is stopped, in
/// seconds: long enough for the door's DNS to have seen it, since a
/// cluster's DNS may keep an answer that long. A shorter wait
/// costs refused requests during a rollout, never two writers.
pub const MIN_READY_SECONDS: u32 = 30;
/// The lease's length in seconds, fixed at 15, which the
/// command takes as `--lease-seconds`.
pub const LEASE_SECONDS: u64 = 15;
/// Seconds between the driver's passes over its team's agents: the default
/// of `tenir session-driver --tick`, which the renderer does not set, and
/// what the keeper counts a pass as when it waits for a driver to read an
/// agent's file.
pub const PASS_SECONDS: u64 = 30;
/// The name of the lease, which is the command's default for `--lease`.
pub const LEASE_NAME: &str = "tenir-session-driver";
/// What one replica asks for, and may use. The team's quota counts both.
pub const CPU_M: u64 = 100;
pub const MEMORY_MI: u64 = 128;
pub const LIMIT_MI: u64 = 256;
/// How many of the driver's pods the team's quota admits at once: its
/// replicas, and one more for a rollout, which starts a new pod before it
/// stops an old one.
pub const QUOTA_PODS: u64 = REPLICAS as u64 + 1;

/// The name of a team's quota, a task team's and an agent team's alike.
pub const QUOTA: &str = "tenir-runs";
/// The label of a namespace whose pods Agent Substrate's own network policy
/// lets reach its API (`manifests/ate-install/ate-system-networkpolicies.yaml`
/// in v1.0.1, `ate-api-server`: the control plane's pods and pods of
/// namespaces labelled so, worker pods excepted). A team's runs namespace
/// holds its session driver, which calls the API, so a team with agents has
/// it; the API still authenticates and authorises every call. Without it the
/// driver's every call ended in `transport error` (suite run 48752027952).
pub const API_ACCESS: (&str, &str) = ("ate.dev/api-access", "true");

/// Where the pod mounts the token for Agent Substrate's API, and the trust
/// bundle that its certificate is verified against: the command's defaults
/// for `--token-file` and `--ca-file`.
const TOKEN_DIR: &str = "/var/run/secrets/ateapi";
const CA_DIR: &str = "/run/servicedns-ca";
/// Where the pod's certificate from the `servicedns` signer is mounted.
const SERVING_DIR: &str = "/run/session-driver/serving";
/// The signer of the certificates for the names of Services, as the door's.
const SIGNER: &str = "servicedns.podcert.ate.dev/identity";
/// Where the pod mounts the trust bundle of the door's client certificate:
/// the default of the command's `--door-ca-file`.
const DOOR_CA_DIR: &str = "/run/podidentity-ca";
/// The signer of the door's client certificate, for its pod's identity
/// (`packs/door/templates/door.yaml`, the door's `client` volume).
const DOOR_SIGNER: &str = "podidentity.podcert.ate.dev/identity";

/// What a team's driver needs from the platform.
pub struct On<'a> {
    /// Tenir's own image, the one the keeper runs.
    pub tenir_image: &'a str,
    /// Agent Substrate's namespace, where its API runs.
    pub substrate_namespace: &'a str,
    /// The Secret that the charter names for Tenir's image, if it does.
    pub pull_secret: Option<&'a str>,
    /// Tenir's own namespace, where the keeper's account is: the keeper
    /// starts an agent's trial in the team's runs namespace.
    pub keeper_namespace: &'a str,
    /// The worker pool's namespace, whose pods the driver reads to see a
    /// worker drain.
    pub pool_namespace: &'a str,
}

/// The name of the Role that lets the keeper start an agent's trial in a
/// team's runs namespace, and of its RoleBinding.
pub const TRIAL_ROLE: &str = "tenir-keeper-trial";

/// The one client a driver's port admits: the door's pod certificate, by
/// its SPIFFE identity, in the door's fixed namespace, the
/// same namespace the driver's network policy lets in.
pub fn door_identity() -> String {
    format!(
        "spiffe://cluster.local/ns/{}/sa/{}",
        door::NAMESPACE,
        door::ACCOUNT
    )
}

/// The arguments of the driver's container: the command and the flags it
/// takes, apart from the ones that its environment sets.
pub fn args(substrate_namespace: &str, pool_namespace: &str) -> Vec<String> {
    [
        "session-driver",
        "--substrate-namespace",
        substrate_namespace,
        "--worker-namespace",
        pool_namespace,
        "--lease-seconds",
        &LEASE_SECONDS.to_string(),
        "--door-identity",
        &door_identity(),
    ]
    .iter()
    .map(|a| (*a).to_owned())
    .collect()
}

/// How long a replica has to stop, in seconds. The command stops within a
/// third of the lease, so the default of 30 holds for a lease up to 15
/// seconds, and a longer lease gets the time it needs.
pub fn grace_seconds(lease_seconds: u64) -> u64 {
    (lease_seconds / 3 + 25).max(30)
}

/// The name of the Role and RoleBinding in the pool's namespace that let
/// `team`'s driver list the worker pods.
pub fn workers_reader(team: &Name) -> String {
    format!("tenir-session-driver-{team}")
}

fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => unreachable!("every object is a JSON object"),
    }
}

fn managed(team: &Name) -> Value {
    json!({ "app.kubernetes.io/managed-by": "tenir", "tenir.dev/team": team.as_str() })
}

fn pod_labels() -> Value {
    json!({ POD_LABEL: NAME, "app.kubernetes.io/managed-by": "tenir" })
}

/// The team's runs namespace, for a team that has none from its tasks,
/// with its quota: the driver's pods during a rollout, and no more, as a
/// task team's quota counts its run drivers.
pub fn namespace(team: &Name) -> Vec<Map<String, Value>> {
    let mut labels = managed(team);
    labels["pod-security.kubernetes.io/enforce"] = json!("restricted");
    labels[API_ACCESS.0] = json!(API_ACCESS.1);
    vec![
        object(json!({
            "apiVersion": "v1",
            "kind": "Namespace",
            "metadata": { "name": runs_namespace(team), "labels": labels },
        })),
        object(json!({
            "apiVersion": "v1",
            "kind": "ResourceQuota",
            "metadata": { "name": QUOTA, "namespace": runs_namespace(team), "labels": managed(team) },
            "spec": { "hard": {
                "pods": QUOTA_PODS.to_string(),
                "requests.cpu": format!("{}m", QUOTA_PODS * CPU_M),
                "requests.memory": format!("{}Mi", QUOTA_PODS * MEMORY_MI),
                "limits.memory": format!("{}Mi", QUOTA_PODS * LIMIT_MI),
            } },
        })),
    ]
}

/// The name of the guard on the keeper's right in `team`'s runs namespace:
/// the admission policy and its binding.
pub fn trial_guard(team: &Name) -> String {
    format!("{TRIAL_ROLE}-{team}")
}

/// The label of the Job that runs an agent's trial, which the keeper may
/// delete.
pub const TRIAL_JOB_LABEL: (&str, &str) = ("tenir.dev/job", "agent-trial");

/// The label that names a trial Job's declaration: the keeper's own.
pub const TRIAL_DECLARATION_LABEL: &str = "tenir.dev/declaration";

/// The labels a trial's Job and its pod may carry: the four the keeper sets,
/// and those Kubernetes adds to a Job's pod template. Any other, such as
/// the session driver's selector labels or one of Agent Substrate's, is
/// refused.
const TRIAL_LABELS: [&str; 8] = [
    "app.kubernetes.io/managed-by",
    TRIAL_DECLARATION_LABEL,
    TRIAL_JOB_LABEL.0,
    "tenir.dev/team",
    "batch.kubernetes.io/controller-uid",
    "batch.kubernetes.io/job-name",
    "controller-uid",
    "job-name",
];

/// How long a trial's Job may run in all, at most: the guard refuses a
/// longer one. The keeper's Job asks for this.
pub const TRIAL_DEADLINE_SECONDS: u64 = 180;

/// The label of the Job that proves a placed agent with its scenarios, as
/// the team's scenario account, which the keeper may delete.
pub const PROOF_JOB_LABEL: (&str, &str) = ("tenir.dev/job", "agent-proof");

/// The label that names the agent a proof's Job proves: the keeper's own.
pub const PROOF_AGENT_LABEL: &str = "tenir.dev/agent";

/// The label that names the version a proof's Job proves: the keeper's own.
pub const PROOF_VERSION_LABEL: &str = "tenir.dev/version";

/// The labels a proof's Job and its pod may carry: the five the keeper
/// sets, and those Kubernetes adds to a Job's pod template.
const PROOF_LABELS: [&str; 9] = [
    "app.kubernetes.io/managed-by",
    PROOF_AGENT_LABEL,
    PROOF_VERSION_LABEL,
    PROOF_JOB_LABEL.0,
    "tenir.dev/team",
    "batch.kubernetes.io/controller-uid",
    "batch.kubernetes.io/job-name",
    "controller-uid",
    "job-name",
];

/// How long a proof's Job may run in all, at most: two hours. Each run of a
/// scenario is a fresh session, whose start alone may take the wakeup
/// probe's 30 seconds, and each answer the agent's answer time, five
/// minutes unless it says: five runs of a request, a suspend and a request
/// take up to 80 minutes at their worst. The Job starts a run only when its
/// worst still fits, and prints what it saw.
pub const PROOF_DEADLINE_SECONDS: u64 = 2 * 60 * 60;

/// The most characters of the plan a proof's Job is given as its last
/// argument: the scenarios' requests, bodies included, and their checks.
pub const PROOF_PLAN_CHARS_MAX: usize = 32 << 10;

/// The signer of the door's serving certificate, whose trust bundle the
/// trial's pod mounts: the only bundle the guard lets it mount.
pub const TRIAL_CA_SIGNER: &str = "servicedns.podcert.ate.dev/identity";

/// How long the door's token in a trial's pod may live, at most.
pub const TRIAL_TOKEN_SECONDS: u64 = 3600;

/// What the guard takes as a trial's ready path: a path of plain
/// characters, with no query, fragment or encoded form ...
pub const TRIAL_READY_PATTERN: &str = "^/[A-Za-z0-9._~!$&()*+,;=:@/-]*$";

/// ... and no `.` or `..` segment.
pub const TRIAL_DOT_SEGMENT: &str = "(^|/)[.][.]?(/|$)";

/// The one argument a trial's Job may add after its seven: the agent serves
/// per tenant, so the Job names no session, and the trial account is its own
/// tenant on the candidate route. A new version of such an agent keeps its
/// `per`, and the session driver answers a per-tenant agent's request that
/// names a session with 400.
pub const TRIAL_PER_TENANT: &str = "--per-tenant";

/// What the guard takes as a trial's URL: a candidate route of `team`'s on
/// the door, whole.
pub fn trial_url_pattern(team: &Name) -> String {
    format!(
        "^https://{}/{team}/[a-z0-9]([-a-z0-9]*[a-z0-9])?/{}/[a-z0-9]([-a-z0-9]*[a-z0-9])?$",
        door::HOST.replace('.', "[.]"),
        door::CANDIDATE
    )
}

/// The account the tasks' run driver runs as, in a team's runs namespace:
/// the keeper starts a task's run there on demand, from its CronJob.
pub const RUN_DRIVER_ACCOUNT: &str = "tenir-run-driver";

/// The guard's rules, each with its own words, which the API server gives
/// back when the rule refuses a Job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardRule {
    /// A task's run carries no label of Agent Substrate's or the driver's.
    Run,
    /// The trial's account.
    Account,
    /// No token of the account's mounted.
    Token,
    /// Tenir's image, with no command, hook, probe or port of its own.
    Container,
    /// The trial's own arguments.
    Arguments,
    /// Run once, within its deadline.
    Once,
    /// No other container, node, placement or security context of its own.
    Pod,
    /// Nothing mounted but the door's token and trust bundle.
    Volumes,
    /// Only the keeper's labels.
    Labels,
    /// The keeper deletes a trial's Job alone.
    Delete,
}

/// The words of `rule` for `team`'s runs namespace: the guard's message, and
/// what a reader of a refusal, such as the suite, looks for.
pub fn guard_words(rule: GuardRule, team: &Name) -> String {
    let namespace = runs_namespace(team);
    match rule {
        GuardRule::Run => format!(
            "a task's run in {namespace} and its pod carry no label of Agent Substrate's and none of the session driver's selector"
        ),
        GuardRule::Account => format!(
            "the keeper's Job in {namespace} runs as {TRIAL_ACCOUNT}, as {SCENARIO_ACCOUNT} for an agent's proof, or as {RUN_DRIVER_ACCOUNT} for a task's run"
        ),
        GuardRule::Token => "the trial's Job mounts no token of its account's".into(),
        GuardRule::Container => "the trial's Job runs Tenir's own image, one container, with no command, working directory, hook, probe or port of its own, no environment and no privilege, and a security context of its own that only drops what the pod's allows: no escalation, a read-only root, capabilities dropped".into(),
        GuardRule::Arguments => format!(
            "the trial's Job runs tenir agent-trial against a candidate route of {team}'s on the door, with a ready path of no dot segment, query or encoded form, and nothing else but {TRIAL_PER_TENANT} for an agent that serves per tenant; a proof's Job runs tenir agent-proof against a candidate route of {team}'s on the door, with its plan of at most {PROOF_PLAN_CHARS_MAX} characters, and nothing else"
        ),
        GuardRule::Once => format!(
            "the trial's Job runs once, within {TRIAL_DEADLINE_SECONDS} seconds, and a proof's within {PROOF_DEADLINE_SECONDS}, with no selector, manager, suspension or failure policy of its own"
        ),
        GuardRule::Pod => "the trial's Job has no other container, no access to its node, and no node, node selector, affinity, toleration, priority or runtime class, host alias, DNS or user namespace of its own, and runs as the keeper sets it, as user 10001 with the runtime's default seccomp profile".into(),
        GuardRule::Volumes => "the trial's Job mounts nothing but a short-lived token for the door and the trust bundle of the door's signer".into(),
        GuardRule::Labels => "the trial's Job and its pod carry the labels the keeper sets and no other, and its pod no annotation".into(),
        GuardRule::Delete => "the keeper deletes a trial's or a proof's Job alone".into(),
    }
}

/// What the guard admits of the keeper's Jobs in the team's runs
/// namespace, in two shapes, one rule and its words each.
///
/// - **A task's run**, a Job whose pod runs as the tasks' run driver, which
///   the keeper starts on demand from the task's CronJob under its older
///   right to create Jobs in a team with tasks: it and its pod carry no
///   label of Agent Substrate's and none of the session driver's selector.
///   Everything else of it is as Tenir renders it, and not pinned here.
/// - **Every other Job is the trial's own**: it runs as the team's trial
///   account, which the session driver admits on the candidate route of a
///   draft version on trial alone, with no token of its own mounted;
///   Tenir's image, told to run `tenir agent-trial` against a candidate
///   route of the team's under the door's address and nothing else, with
///   no command, hook or probe of its own; no environment, privilege,
///   Secret, node, toleration, priority or runtime class of its own; once,
///   within [`TRIAL_DEADLINE_SECONDS`]; and only the labels the keeper sets.
/// - **An agent's proof**, a Job labelled [`PROOF_JOB_LABEL`], is held to
///   the same rules with three differences: it runs as the team's scenario
///   account, which the session driver admits on the candidate route of the
///   team's agents alone and on no serving route; it runs `tenir
///   agent-proof` against a candidate route of the team's, with its plan, at
///   most [`PROOF_PLAN_CHARS_MAX`] characters, as its one other argument;
///   and it may run for [`PROOF_DEADLINE_SECONDS`]. Its labels name the
///   agent it proves in place of a declaration.
///
/// The keeper deletes a trial's or a proof's Job alone. A pod of Agent Substrate's access
/// label gets the session driver's identity, editor of the team's
/// atespace, and one of the driver's selector labels joins its Service, so
/// a Job of any other shape would make the keeper's right a way into the
/// team's agents.
///
/// Each rule is written for Kubernetes' CEL: a field that may be absent is
/// asked with `has()` before it is read, a list's length with `size()`, and
/// text with `matches()` (RE2), anchored at both ends. A rule that fails to
/// evaluate refuses, since the policy fails closed. Every rule of a create
/// reads `request.operation == 'DELETE' ||`, so that a delete is judged by
/// its own rule alone, and each rule names the shape it holds.
pub fn trial_rules(team: &Name, on: &On<'_>) -> Vec<(String, String)> {
    let spec = "object.spec.template.spec";
    let meta = "object.spec.template.metadata";
    let image = on.tenir_image.replace('\'', "");
    let run = format!(
        "(has({spec}.serviceAccountName) && {spec}.serviceAccountName == '{RUN_DRIVER_ACCOUNT}' && (!has({spec}.serviceAccount) || {spec}.serviceAccount == '{RUN_DRIVER_ACCOUNT}'))"
    );
    // A proof's Job is told apart by its own label; any other Job of the
    // keeper's that is not a task's run is held to the trial's rules.
    let proof = format!(
        "(has(object.metadata.labels) && '{0}' in object.metadata.labels && object.metadata.labels['{0}'] == '{1}')",
        PROOF_JOB_LABEL.0, PROOF_JOB_LABEL.1
    );
    let trial = |rule: String| format!("request.operation == 'DELETE' || {run} || ({rule})");
    // The rule of a trial's Job and the rule of a proof's, by its label.
    let either = |trial_rule: String, proof_rule: String| {
        format!(
            "request.operation == 'DELETE' || {run} || ({proof} ? ({proof_rule}) : ({trial_rule}))"
        )
    };
    let of_run = |rule: String| format!("request.operation == 'DELETE' || !{run} || ({rule})");
    let listed = |keys: &[&str]| {
        keys.iter()
            .map(|k| format!("'{k}'"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let (trial_keys, proof_keys) = (listed(&TRIAL_LABELS), listed(&PROOF_LABELS));
    let labels_only = |at: &str| {
        format!(
            "has({at}.labels) && {at}.labels.all(k, k in [{trial_keys}]) && {at}.labels['app.kubernetes.io/managed-by'] == 'tenir' && {at}.labels['{}'] == '{}' && {at}.labels['tenir.dev/team'] == '{team}' && {at}.labels['{TRIAL_DECLARATION_LABEL}'].matches('^[0-9]+$')",
            TRIAL_JOB_LABEL.0, TRIAL_JOB_LABEL.1
        )
    };
    let proof_labels_only = |at: &str| {
        format!(
            "has({at}.labels) && {at}.labels.all(k, k in [{proof_keys}]) && {at}.labels['app.kubernetes.io/managed-by'] == 'tenir' && {at}.labels['{}'] == '{}' && {at}.labels['tenir.dev/team'] == '{team}' && {at}.labels['{PROOF_AGENT_LABEL}'].matches('^[a-z0-9]([-a-z0-9]*[a-z0-9])?$') && {at}.labels['{PROOF_VERSION_LABEL}'].matches('^[a-z0-9]([-a-z0-9]*[a-z0-9])?$')",
            PROOF_JOB_LABEL.0, PROOF_JOB_LABEL.1
        )
    };
    let not_driver = |at: &str| {
        format!(
            "!has({at}.labels) || {at}.labels.all(k, !k.contains('ate.dev') && !(k == '{POD_LABEL}' && {at}.labels[k] == '{NAME}'))"
        )
    };
    let url = trial_url_pattern(team);
    let arg = |i: usize| format!("{spec}.containers[0].args[{i}]");
    let account = |name: &str| {
        format!(
            "{spec}.serviceAccountName == '{name}' && (!has({spec}.serviceAccount) || {spec}.serviceAccount == '{name}')"
        )
    };
    let once = |deadline: u64| {
        format!(
            "{spec}.restartPolicy == 'Never' && has(object.spec.backoffLimit) && object.spec.backoffLimit == 0 && has(object.spec.activeDeadlineSeconds) && object.spec.activeDeadlineSeconds <= {deadline} && (!has(object.spec.parallelism) || object.spec.parallelism == 1) && (!has(object.spec.completions) || object.spec.completions == 1) && (!has(object.spec.manualSelector) || object.spec.manualSelector == false) && !has(object.spec.managedBy) && (!has(object.spec.suspend) || object.spec.suspend == false) && !has(object.spec.podFailurePolicy)"
        )
    };
    let no_annotations = format!("(!has({meta}.annotations) || size({meta}.annotations) == 0)");
    vec![
        (
            of_run(format!(
                "({}) && (!has({meta}) || ({}))",
                not_driver("object.metadata"),
                not_driver(meta)
            )),
            guard_words(GuardRule::Run, team),
        ),
        (
            either(account(TRIAL_ACCOUNT), account(SCENARIO_ACCOUNT)),
            guard_words(GuardRule::Account, team),
        ),
        (
            trial(format!(
                "has({spec}.automountServiceAccountToken) && {spec}.automountServiceAccountToken == false"
            )),
            guard_words(GuardRule::Token, team),
        ),
        (
            trial(format!(
                "size({spec}.containers) == 1 && {spec}.containers.all(c, c.image == '{image}' && !has(c.command) && !has(c.workingDir) && !has(c.env) && !has(c.envFrom) && !has(c.lifecycle) && !has(c.livenessProbe) && !has(c.readinessProbe) && !has(c.startupProbe) && !has(c.ports) && has(c.securityContext) && has(c.securityContext.allowPrivilegeEscalation) && c.securityContext.allowPrivilegeEscalation == false && (!has(c.securityContext.readOnlyRootFilesystem) || c.securityContext.readOnlyRootFilesystem == true) && (!has(c.securityContext.capabilities) || !has(c.securityContext.capabilities.add)) && !has(c.securityContext.privileged) && !has(c.securityContext.runAsUser) && !has(c.securityContext.runAsGroup) && !has(c.securityContext.runAsNonRoot) && !has(c.securityContext.seccompProfile) && !has(c.securityContext.seLinuxOptions) && !has(c.securityContext.windowsOptions) && !has(c.securityContext.appArmorProfile) && (!has(c.securityContext.procMount) || c.securityContext.procMount == 'Default'))"
            )),
            guard_words(GuardRule::Container, team),
        ),
        (
            either(
                format!(
                    "has({spec}.containers[0].args) && (size({spec}.containers[0].args) == 7 || (size({spec}.containers[0].args) == 8 && {spec}.containers[0].args[7] == '{TRIAL_PER_TENANT}')) && {} == 'agent-trial' && {} == '--url' && {}.matches('{url}') && {} == '--ready' && {}.matches('{TRIAL_READY_PATTERN}') && !{}.matches('{TRIAL_DOT_SEGMENT}') && {} == '--within-seconds' && {}.matches('^[0-9]{{1,3}}$')",
                    arg(0),
                    arg(1),
                    arg(2),
                    arg(3),
                    arg(4),
                    arg(4),
                    arg(5),
                    arg(6)
                ),
                format!(
                    "has({spec}.containers[0].args) && size({spec}.containers[0].args) == 5 && {} == 'agent-proof' && {} == '--url' && {}.matches('{url}') && {} == '--plan' && size({}) <= {PROOF_PLAN_CHARS_MAX}",
                    arg(0),
                    arg(1),
                    arg(2),
                    arg(3),
                    arg(4)
                ),
            ),
            guard_words(GuardRule::Arguments, team),
        ),
        (
            either(once(TRIAL_DEADLINE_SECONDS), once(PROOF_DEADLINE_SECONDS)),
            guard_words(GuardRule::Once, team),
        ),
        (
            trial(format!(
                "!has({spec}.initContainers) && !has({spec}.ephemeralContainers) && (!has({spec}.hostNetwork) || {spec}.hostNetwork == false) && (!has({spec}.hostPID) || {spec}.hostPID == false) && (!has({spec}.hostIPC) || {spec}.hostIPC == false) && !has({spec}.nodeName) && !has({spec}.tolerations) && !has({spec}.priorityClassName) && !has({spec}.runtimeClassName) && !has({spec}.hostAliases) && !has({spec}.dnsConfig) && (!has({spec}.dnsPolicy) || {spec}.dnsPolicy == 'ClusterFirst') && !has({spec}.nodeSelector) && !has({spec}.affinity) && !has({spec}.hostUsers) && has({spec}.securityContext) && {spec}.securityContext.runAsNonRoot == true && {spec}.securityContext.runAsUser == 10001 && {spec}.securityContext.runAsGroup == 10001 && {spec}.securityContext.seccompProfile.type == 'RuntimeDefault' && !has({spec}.securityContext.fsGroup) && !has({spec}.securityContext.fsGroupChangePolicy) && !has({spec}.securityContext.supplementalGroups) && !has({spec}.securityContext.sysctls) && !has({spec}.securityContext.seLinuxOptions) && !has({spec}.securityContext.windowsOptions) && !has({spec}.securityContext.appArmorProfile)"
            )),
            guard_words(GuardRule::Pod, team),
        ),
        (
            trial(format!(
                "!has({spec}.volumes) || {spec}.volumes.all(v, has(v.projected) && v.projected.sources.all(s, !has(s.secret) && !has(s.configMap) && !has(s.downwardAPI) && ((has(s.serviceAccountToken) && s.serviceAccountToken.audience == '{}' && (!has(s.serviceAccountToken.expirationSeconds) || s.serviceAccountToken.expirationSeconds <= {TRIAL_TOKEN_SECONDS})) || (has(s.clusterTrustBundle) && s.clusterTrustBundle.signerName == '{TRIAL_CA_SIGNER}' && !has(s.clusterTrustBundle.name)))))",
                door::AUDIENCE
            )),
            guard_words(GuardRule::Volumes, team),
        ),
        (
            either(
                format!(
                    "({}) && has({meta}) && ({}) && {no_annotations}",
                    labels_only("object.metadata"),
                    labels_only(meta)
                ),
                format!(
                    "({}) && has({meta}) && ({}) && {no_annotations}",
                    proof_labels_only("object.metadata"),
                    proof_labels_only(meta)
                ),
            ),
            guard_words(GuardRule::Labels, team),
        ),
        (
            format!(
                "request.operation != 'DELETE' || (has(oldObject.metadata.labels) && '{0}' in oldObject.metadata.labels && (oldObject.metadata.labels['{0}'] == '{1}' || oldObject.metadata.labels['{0}'] == '{2}'))",
                TRIAL_JOB_LABEL.0, TRIAL_JOB_LABEL.1, PROOF_JOB_LABEL.1
            ),
            guard_words(GuardRule::Delete, team),
        ),
    ]
}

/// The team's scenario account: the scenario and `tenir call` Jobs run as
/// it, and the door tells the driver that it is the caller. It holds no
/// right in Kubernetes.
///
/// Beside it, the team's trial account, which holds none either, and the
/// guard on the keeper's right to start a trial's Job here: an admission
/// policy on this namespace's Jobs that admits from the keeper only the
/// trial's own Job ([`trial_rules`]), and lets it delete only that Job, with
/// its binding. The right itself, [`trial_right`], is in a file of its own
/// applied after this one, so that it never comes before its guard; and the
/// keeper reads the guard on the cluster before it uses the right.
pub fn scenario(team: &Name, on: &On<'_>) -> Vec<Map<String, Value>> {
    let account = |name: &str| {
        let mut account = json!({
            "apiVersion": "v1",
            "kind": "ServiceAccount",
            "metadata": {
                "name": name,
                "namespace": runs_namespace(team),
                "labels": managed(team),
            },
        });
        if let Some(secret) = on.pull_secret {
            account["imagePullSecrets"] = json!([{ "name": secret }]);
        }
        object(account)
    };
    let namespace = runs_namespace(team);
    let keeper = format!("system:serviceaccount:{}:tenir-keeper", on.keeper_namespace);
    let guard = trial_guard(team);
    let validations: Vec<Value> = trial_rules(team, on)
        .into_iter()
        .map(|(expression, message)| json!({ "expression": expression, "message": message }))
        .collect();
    vec![
        account(SCENARIO_ACCOUNT),
        account(TRIAL_ACCOUNT),
        object(json!({
            "apiVersion": "admissionregistration.k8s.io/v1",
            "kind": "ValidatingAdmissionPolicy",
            "metadata": { "name": guard, "labels": managed(team) },
            "spec": {
                "failurePolicy": "Fail",
                "matchConstraints": {
                    "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": namespace } },
                    "resourceRules": [{
                        "apiGroups": ["batch"],
                        "apiVersions": ["*"],
                        "operations": ["CREATE", "UPDATE", "DELETE"],
                        "resources": ["jobs"],
                    }],
                },
                "matchConditions": [{
                    "name": "the-keeper",
                    "expression": format!("request.userInfo.username == '{keeper}'"),
                }],
                "validations": validations,
            },
        })),
        object(json!({
            "apiVersion": "admissionregistration.k8s.io/v1",
            "kind": "ValidatingAdmissionPolicyBinding",
            "metadata": { "name": guard, "labels": managed(team) },
            "spec": {
                "policyName": guard,
                "validationActions": ["Deny"],
            },
        })),
    ]
}

/// The keeper's right to start an agent's trial in the team's runs
/// namespace: to create and delete Jobs there alone. It reads the trial's
/// line from its pod's status, the container's termination message, with
/// the reading rights it already has. Kubernetes checks no account, image or
/// label on a Job's create, so this right is rendered in a file of its own,
/// applied after the guard on it ([`scenario`]): on a cluster that does not
/// take the guard, the right is never applied.
pub fn trial_right(team: &Name, on: &On<'_>) -> Vec<Map<String, Value>> {
    let namespace = runs_namespace(team);
    vec![
        object(json!({
            "apiVersion": "rbac.authorization.k8s.io/v1",
            "kind": "Role",
            "metadata": { "name": TRIAL_ROLE, "namespace": namespace, "labels": managed(team) },
            "rules": [
                { "apiGroups": ["batch"], "resources": ["jobs"], "verbs": ["create", "delete"] },
            ],
        })),
        object(json!({
            "apiVersion": "rbac.authorization.k8s.io/v1",
            "kind": "RoleBinding",
            "metadata": { "name": TRIAL_ROLE, "namespace": namespace, "labels": managed(team) },
            "roleRef": { "apiGroup": "rbac.authorization.k8s.io", "kind": "Role", "name": TRIAL_ROLE },
            "subjects": [{ "kind": "ServiceAccount", "name": "tenir-keeper", "namespace": on.keeper_namespace }],
        })),
    ]
}

/// What an agent's trial pod asks for, and may use, at most: within one
/// replica of the session driver's, so that the room the team's quota keeps
/// for a rollout of its driver holds a trial while no rollout is under way.
pub const TRIAL_CPU_M: u64 = 50;
pub const TRIAL_MEMORY_MI: u64 = 64;
const _: () = assert!(TRIAL_CPU_M <= CPU_M && TRIAL_MEMORY_MI <= MEMORY_MI);

/// What the driver may read in the worker pool's namespace, in a file of
/// its own beside the driver's (as a task team's run driver's
/// `workers.yaml`): the worker pods, listed. A pod marked for deletion is a
/// draining worker, whose sessions the driver suspends.
/// Agent Substrate refuses a team's editor the workers' list (a global call, as a real Agent Substrate showed), so the
/// pods are where the driver learns it.
pub fn workers(team: &Name, on: &On<'_>) -> Vec<Map<String, Value>> {
    let namespace = runs_namespace(team);
    let managed = managed(team);
    vec![
        object(json!({
            "apiVersion": "rbac.authorization.k8s.io/v1",
            "kind": "Role",
            "metadata": { "name": workers_reader(team), "namespace": on.pool_namespace, "labels": managed },
            "rules": [
                { "apiGroups": [""], "resources": ["pods"], "verbs": ["list"] },
            ],
        })),
        object(json!({
            "apiVersion": "rbac.authorization.k8s.io/v1",
            "kind": "RoleBinding",
            "metadata": { "name": workers_reader(team), "namespace": on.pool_namespace, "labels": managed },
            "roleRef": { "apiGroup": "rbac.authorization.k8s.io", "kind": "Role", "name": workers_reader(team) },
            "subjects": [{ "kind": "ServiceAccount", "name": NAME, "namespace": namespace }],
        })),
    ]
}

/// The driver's objects.
pub fn driver(team: &Name, on: &On<'_>) -> Vec<Map<String, Value>> {
    let namespace = runs_namespace(team);
    let managed = managed(team);
    let selector = json!({ POD_LABEL: NAME });
    let mut account = json!({
        "apiVersion": "v1",
        "kind": "ServiceAccount",
        "metadata": { "name": NAME, "namespace": namespace, "labels": managed },
    });
    // Tenir names the Secret and makes none: the user makes it in this
    // namespace, as in Tenir's own.
    if let Some(secret) = on.pull_secret {
        account["imagePullSecrets"] = json!([{ "name": secret }]);
    }
    vec![
        object(account),
        // Only what the command calls. It lists the team's agents'
        // ConfigMaps by their label (`ConfigMaps::agents`); it creates its
        // Lease once, then reads and replaces it (`Writer::take_lease`,
        // `hand_back_lease`); and it creates and patches Events in its own
        // namespace, which the driver's Events pull request writes. Beside
        // Agent Substrate's API, with its own token, it reads only the
        // worker pods ([`workers`]).
        object(json!({
            "apiVersion": "rbac.authorization.k8s.io/v1",
            "kind": "Role",
            "metadata": { "name": NAME, "namespace": namespace, "labels": managed },
            "rules": [
                { "apiGroups": [""], "resources": ["configmaps"], "verbs": ["list"] },
                { "apiGroups": ["coordination.k8s.io"], "resources": ["leases"], "verbs": ["create"] },
                { "apiGroups": ["coordination.k8s.io"], "resources": ["leases"],
                  "resourceNames": [LEASE_NAME], "verbs": ["get", "update"] },
                { "apiGroups": [""], "resources": ["events"], "verbs": ["create", "patch"] },
            ],
        })),
        object(json!({
            "apiVersion": "rbac.authorization.k8s.io/v1",
            "kind": "RoleBinding",
            "metadata": { "name": NAME, "namespace": namespace, "labels": managed },
            "roleRef": { "apiGroup": "rbac.authorization.k8s.io", "kind": "Role", "name": NAME },
            "subjects": [{ "kind": "ServiceAccount", "name": NAME, "namespace": namespace }],
        })),
        // Headless: the door's cluster holds each replica and finds the
        // leader by gRPC's health check on this port. A
        // replica that is not ready is not listed.
        object(json!({
            "apiVersion": "v1",
            "kind": "Service",
            "metadata": { "name": NAME, "namespace": namespace, "labels": managed },
            "spec": {
                "clusterIP": "None",
                "publishNotReadyAddresses": false,
                "selector": selector,
                "ports": [{ "name": "grpc", "port": GRPC_PORT, "targetPort": GRPC_PORT, "protocol": "TCP" }],
            },
        })),
        object(json!({
            "apiVersion": "apps/v1",
            "kind": "Deployment",
            "metadata": { "name": NAME, "namespace": namespace, "labels": managed },
            "spec": {
                "replicas": REPLICAS,
                // The default rolling update, which for two replicas is one
                // pod more and none less (25% of two, rounded up and down):
                // a new replica starts beside both old ones, and an old one
                // stops only once the new one has been ready for
                // `minReadySeconds`. A replica's readiness does not follow
                // the lease, so the new one is ready as a standby before an
                // old one goes.
                "minReadySeconds": MIN_READY_SECONDS,
                "selector": { "matchLabels": selector },
                "template": {
                    "metadata": { "labels": pod_labels() },
                    "spec": {
                        "serviceAccountName": NAME,
                        "enableServiceLinks": false,
                        "securityContext": {
                            "runAsNonRoot": true,
                            "runAsUser": 10001,
                            "runAsGroup": 10001,
                            "seccompProfile": { "type": "RuntimeDefault" },
                        },
                        // The command stops within a third of the lease.
                        "terminationGracePeriodSeconds": grace_seconds(LEASE_SECONDS),
                        "topologySpreadConstraints": [{
                            "maxSkew": 1,
                            "topologyKey": "kubernetes.io/hostname",
                            "whenUnsatisfiable": "ScheduleAnyway",
                            "labelSelector": { "matchLabels": selector },
                        }],
                        "containers": [{
                            "name": NAME,
                            "image": on.tenir_image,
                            "args": args(on.substrate_namespace, on.pool_namespace),
                            "env": [
                                { "name": "POD_NAME", "valueFrom": { "fieldRef": { "fieldPath": "metadata.name" } } },
                                { "name": "POD_NAMESPACE", "valueFrom": { "fieldRef": { "fieldPath": "metadata.namespace" } } },
                                { "name": "TENIR_TEAM", "value": team.as_str() },
                            ],
                            "ports": [
                                { "name": "grpc", "containerPort": GRPC_PORT },
                                { "name": "probes", "containerPort": PROBES_PORT },
                            ],
                            // Ready on the leader and the standby alike, and
                            // alive while the loop that keeps the lease goes
                            // round: neither probe says who leads.
                            "readinessProbe": {
                                "httpGet": { "path": "/readyz", "port": "probes" },
                                "periodSeconds": 10,
                                "timeoutSeconds": 1,
                                "failureThreshold": 3,
                            },
                            "livenessProbe": {
                                "httpGet": { "path": "/healthz", "port": "probes" },
                                "periodSeconds": 10,
                                "timeoutSeconds": 1,
                                "failureThreshold": 3,
                            },
                            "resources": {
                                "requests": { "cpu": format!("{CPU_M}m"), "memory": format!("{MEMORY_MI}Mi") },
                                "limits": { "memory": format!("{LIMIT_MI}Mi") },
                            },
                            "securityContext": {
                                "allowPrivilegeEscalation": false,
                                "readOnlyRootFilesystem": true,
                                "runAsNonRoot": true,
                                "capabilities": { "drop": ["ALL"] },
                            },
                            "volumeMounts": [
                                { "name": "ateapi-token", "mountPath": TOKEN_DIR, "readOnly": true },
                                { "name": "servicedns-ca", "mountPath": CA_DIR, "readOnly": true },
                                { "name": "serving", "mountPath": SERVING_DIR, "readOnly": true },
                                { "name": "podidentity-ca", "mountPath": DOOR_CA_DIR, "readOnly": true },
                            ],
                        }],
                        "volumes": [
                            // The account's token for Agent Substrate's API.
                            { "name": "ateapi-token", "projected": { "sources": [{
                                "serviceAccountToken": {
                                    "audience": format!("api.{}.svc", on.substrate_namespace),
                                    "expirationSeconds": 3600,
                                    "path": "token",
                                } }] } },
                            // What the API's certificate is verified against.
                            { "name": "servicedns-ca", "projected": { "sources": [{
                                "clusterTrustBundle": {
                                    "signerName": SIGNER,
                                    "labelSelector": { "matchLabels": { "podcert.ate.dev/canarying": "live" } },
                                    "path": "trust-bundle.pem",
                                } }] } },
                            // The driver's certificate, for the name of its
                            // Service: session-driver.tenir-runs-<team>.svc.
                            { "name": "serving", "projected": { "sources": [{
                                "podCertificate": {
                                    "signerName": SIGNER,
                                    "keyType": "ECDSAP256",
                                    "credentialBundlePath": "credential-bundle.pem",
                                } }] } },
                            // What the door's client certificate is verified
                            // against: the driver admits the door alone.
                            { "name": "podidentity-ca", "projected": { "sources": [{
                                "clusterTrustBundle": {
                                    "signerName": DOOR_SIGNER,
                                    "labelSelector": { "matchLabels": { "podcert.ate.dev/canarying": "live" } },
                                    "path": "trust-bundle.pem",
                                } }] } },
                        ],
                    },
                },
            },
        })),
        object(json!({
            "apiVersion": "policy/v1",
            "kind": "PodDisruptionBudget",
            "metadata": { "name": NAME, "namespace": namespace, "labels": managed },
            "spec": { "minAvailable": 1, "selector": { "matchLabels": selector } },
        })),
        // The door's pods reach the driver on its port, from the door's
        // fixed namespace, the one `--door-identity` names; no pod reaches
        // the probes' port: the kubelet's probes come from the node, which
        // this policy does not name. A network plugin that also blocks the
        // node's probes needs a rule of its own for it.
        object(json!({
            "apiVersion": "networking.k8s.io/v1",
            "kind": "NetworkPolicy",
            "metadata": { "name": NAME, "namespace": namespace, "labels": managed },
            "spec": {
                "podSelector": { "matchLabels": selector },
                "policyTypes": ["Ingress"],
                "ingress": [{
                    "from": [{ "namespaceSelector": { "matchLabels": {
                        "kubernetes.io/metadata.name": door::NAMESPACE } } }],
                    "ports": [{ "protocol": "TCP", "port": GRPC_PORT }],
                }],
            },
        })),
    ]
}

#[cfg(test)]
mod tests {
    use super::grace_seconds;

    #[test]
    fn the_grace_period_follows_the_lease() {
        assert_eq!(grace_seconds(15), 30);
        assert_eq!(grace_seconds(60), 45);
        assert_eq!(grace_seconds(300), 125);
        // A third of the lease, which the command's stop is bounded by,
        // always fits with room to spare.
        for lease in [6, 15, 90, 3600] {
            assert!(grace_seconds(lease) > lease / 3 + 20, "{lease}");
        }
    }
}
