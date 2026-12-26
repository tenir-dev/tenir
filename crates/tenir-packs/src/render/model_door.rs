// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The door in front of models: an Envoy of its own, apart from the agents'
//! door, that every caller of every model goes through.
//!
//! A request passes in this order:
//!
//! 1. Before a route is chosen, the headers by which a caller could steer the
//!    pods or this door go ([`STEERING_PREFIXES`], [`STEERING_HEADERS`]).
//! 2. The token filter verifies the caller's service account token, for the
//!    audience [`AUDIENCE`], against the API server's keys from the key relay
//!    that the agents' door has too ([`door::KEY_RELAY`]).
//! 3. The route is the model's, by the path `/<team>/<model>/v1/…`. It admits
//!    the callers that the record lists for the model and nobody else. Of a
//!    version that is still being proven it has only the path
//!    `/<team>/<model>@<id>/v1/…`, which admits the team's proof
//!    ([`PROOF_ACCOUNT`]) alone.
//! 4. The route picks a version by weight and sets the objective of the
//!    request's class for that version.
//! 5. That version's router is asked which pod should answer. It is shown the
//!    headers it needs and no other ([`ROUTER_HEADERS`]), so nothing else that
//!    a caller sends can steer it. While it does not answer, any ready pod of
//!    the version does. It hears nothing of a request that the door refused
//!    before this step.
//! 6. The pod is called. A connection that fails is tried on another pod.
//!
//! While a task or an agent on the platform names a model in its
//! `reach.models`, the door also takes the tokens that Agent Substrate signs
//! for their runs and sessions, and has a second name for them,
//! [`WORKLOADS_HOST`]. Without one, nothing of this is there: a cluster that
//! only serves models has no Agent Substrate.
//!
//! What moves with the record is two files of one ConfigMap,
//! [`ROUTES_CONFIG_MAP`], rendered from `models`, `retiredModels` and
//! `formerCallers` in `platform.yaml` alone: the routes and the clusters. Envoy
//! watches them and takes a new version without a restart. Everything else is
//! in the pack's own ConfigMap, and a change of it rolls the pods.
//!
//! The access log says which model answered whom and how it went. It never
//! holds a prompt, an answer, a path or a token.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use tenir_record::agent::Caller;
use tenir_record::model::{FormerCaller, ModelPhase, ModelVersion, PlacedModel, RetiredModel};
use tenir_record::traffic::PlacedClass;
use tenir_record::values::WorkloadRef;
use tenir_record::{Name, Platform, RecordPath, RelPath, Tree};

use super::door::{self, TYPE_URL};
use super::{Generated, Marks, RenderError, yaml};
use crate::index::Index;

/// The pack that holds the door.
pub const PACK: &str = "model-door";
/// The door's namespace. Its address, the tokens' audience and the names in
/// its certificate all hold it, so no platform file may set another.
pub const NAMESPACE: &str = "tenir-models";
pub const SERVICE: &str = "door";
pub const HOST: &str = "door.tenir-models.svc";
/// The audience that a caller's token is made for.
pub const AUDIENCE: &str = "https://door.tenir-models.svc";
/// The door's second name, by which the egress gateway of Agent Substrate
/// calls it for a task or an agent.
///
/// The gateway calls a host only when the host's certificate is one of the
/// public web's or of the signer that gives every Service of the cluster its
/// certificate. The certificate for [`HOST`] is neither: it comes from the
/// door's own authority, which pods trust and which needs no Agent Substrate.
/// Envoy shows one certificate for one name, so [`HOST`] cannot have both.
/// The other way, the gateway trusting the door's authority too, would have it
/// trust that authority for every host that any task or agent calls, and needs
/// a restart of the gateway on every cluster.
///
/// It is one door all the same: the same pods and port, the same checks, the
/// same routes with the same callers, and tokens for the same [`AUDIENCE`]. A
/// pod that calls this name is answered as it is at the other.
pub const WORKLOADS_HOST: &str = "workloads.tenir-models.svc";
/// The Service behind it.
pub const WORKLOADS_SERVICE: &str = "workloads";
/// The pods of the egress gateway, by their label `app`.
const GATEWAY: &str = "atenet-egress";
pub const ACCOUNT: &str = "door";
pub const DEPLOYMENT: &str = "door";
/// The callers' listener, and what Envoy's counters of it are named by.
pub const LISTENER: &str = "door";
/// The ConfigMap of the routes and the clusters, rendered under
/// `models/door/`, and the two files in it.
pub const ROUTES_CONFIG_MAP: &str = "door-routes";
pub const ROUTES_FILE: &str = "routes.yaml";
pub const CLUSTERS_FILE: &str = "clusters.yaml";
/// The ConfigMap that holds the public certificate of the authority that
/// signs the door's, for callers to trust.
pub const CA_CONFIG_MAP: &str = "door-ca";

/// The service account that proves a version before it serves, in the
/// team's namespace of models. The proof's path admits it and nobody else.
pub const PROOF_ACCOUNT: &str = "tenir-proof";

/// The header by which a caller names a class of the model.
pub const CLASS_HEADER: &str = "tenir-class";
/// The header by which the door tells a version's router the class, as the
/// name of the InferenceObjective `<model>-<id>-<class>`.
pub const OBJECTIVE_HEADER: &str = "x-llm-d-inference-objective";
/// Where a version's router says which pod should answer, in Envoy's dynamic
/// metadata: the namespace and the key.
pub const CHOICE_NAMESPACE: &str = "envoy.lb";
pub const CHOICE_KEY: &str = "x-gateway-destination-endpoint";

/// The headers that a version's router is shown, of a request and of its
/// answer. A list of what it may see, and not of what it may not: the router
/// acts on many headers of its own and of its plugins, such as `prefer`, by
/// which a caller could learn whether a pod holds a prompt already, and a
/// later router may act on more. A caller's `traceparent` is not among them, so
/// a router that traces starts a trace of its own.
pub const ROUTER_HEADERS: &[&str] = &[
    ":method",
    ":path",
    ":status",
    "content-length",
    "content-type",
    "x-request-id",
    OBJECTIVE_HEADER,
];

/// The beginnings of the headers that steer the pods or this door, or that
/// say what the router decided. A caller's are dropped before a route is
/// chosen.
pub const STEERING_PREFIXES: &[&str] = &[
    "x-gateway-",
    "x-llm-d-",
    door::ENVOY_PREFIX,
    door::DOOR_PREFIX,
];
/// The other headers by which one part of a model's serving tells another
/// what to do.
pub const STEERING_HEADERS: &[&str] = &[
    "x-slo-ttft-ms",
    "x-slo-tpot-ms",
    "x-prefiller-host-port",
    "x-encoder-hosts-ports",
    "x-data-parallel-host-port",
    "x-data-parallel-rank",
    "x-kv-cache-source-host-port",
    "x-original-path",
    "x-forwarded-path",
    "x-session-token",
    // The model's server then answers with its load.
    "endpoint-load-metrics-format",
];

/// The port of a version's router that answers which pod, over TLS with a
/// certificate it signs itself, and the port of its health, in clear text.
pub const ROUTER_PORT: u16 = 9002;
pub const ROUTER_HEALTH_PORT: u16 = 9003;
/// The service name of the router's health: it says "not serving" as soon as
/// the router begins to stop. Its other port never does.
pub const ROUTER_HEALTH_SERVICE: &str = "readiness";
/// The port of the model's server.
pub const POD_PORT: u16 = 8000;

/// How often the door asks a version's router for its health, and how long
/// it waits. One failure takes the router out, and one success takes it back.
pub const ROUTER_HEALTH_INTERVAL: &str = "1s";
pub const ROUTER_HEALTH_TIMEOUT: &str = "1s";
/// How often the door pings a router's connection, and how long it waits for
/// the answer. A router that froze keeps its streams open, and a health check
/// that fails does not close them: the ping does. A request that waited there
/// is told to come again, and an answer that had begun is cut, since it
/// passes through the router too. New requests do not wait for it: the health
/// check sends them past the router within two seconds.
///
/// The interval is long because the router counts pings against the door. Its
/// gRPC server, as v0.10.0 starts it, allows one ping every five minutes on a
/// connection where it sends nothing, and closes the connection, with every
/// request on it, at the fourth that comes sooner. An answer that is not
/// streamed is such a silence from its first token to its last: with a ping
/// each second it was cut after five seconds (CI's job `door`). Four pings
/// at this interval take longer than the longest silence the door allows
/// ([`IDLE_ANSWER`]). Envoy adds up to 15 percent to the interval, so what
/// waits hears within five minutes. From v1.1.0 the router allows one every ten seconds.
pub const ROUTER_PING_INTERVAL: &str = "240s";
pub const ROUTER_PING_PATIENCE: &str = "2s";
/// How long a connection to a router stays open with no request on it: less
/// than a ping's interval, so that a request never begins on a connection
/// that has pings counted against it.
pub const ROUTER_IDLE_CONNECTION: &str = "60s";
/// How often the names of the routers and pods are looked up.
pub const DNS_REFRESH: &str = "2s";

/// How long a request may go without a byte either way: a long prompt
/// that waits for its turn sends none. An answer as a whole has no limit.
pub const IDLE_ANSWER: &str = "600s";
/// How many bytes a caller's HTTP/2 stream and connection may send before
/// the door reads them. A prompt of 100,000 tokens is about half a megabyte.
pub const STREAM_WINDOW_BYTES: u32 = 256 * 1024;
pub const CONNECTION_WINDOW_BYTES: u32 = 1024 * 1024;
/// How much of a request's body the door keeps, to send it to another pod
/// when the first one takes no connection. A longer body is answered as well,
/// and has one try. Without this the door keeps no more than a stream's
/// window on HTTP/2, less than a prompt of 100,000 tokens, which is about half
/// a megabyte. Envoy holds what it keeps until the answer ends, so this also
/// bounds what one caller can make a door pod hold: with 4 MiB, 300 long
/// prompts at once took more than the pod has.
pub const KEPT_BODY_BYTES: u32 = 1024 * 1024;
/// How long a connection to a pod stays open with no request on it. The
/// model's server closes one after five seconds, and a request sent at that
/// moment would be lost.
pub const POD_IDLE_CONNECTION: &str = "4s";
/// How long a stopping door pod waits at most for the answers in flight. An
/// answer of a model has no limit of its own, as an agent's has: this is as
/// long as the door waits for one that is silent ([`IDLE_ANSWER`]). An answer
/// that needs longer after its pod began to stop is cut.
pub const STOP_MOST_SECONDS: u64 = 600;
/// The door pod's `terminationGracePeriodSeconds`, with the time that the
/// agents' door has after its longest wait.
pub const STOP_GRACE_SECONDS: u64 =
    STOP_MOST_SECONDS + door::STOP_GRACE_SECONDS - door::STOP_MOST_SECONDS;
/// The requests, connections and waiting requests that one cluster may have:
/// more than the callers' connections can bring to one version. What bounds
/// a model's load is its router's queue.
pub const UPSTREAM_LIMIT: u32 = 20_000;

/// The pack's templates that render from the API server's issuer.
pub const ISSUER_RENDERS: [&str; 2] = ["door.yaml", "config.yaml"];

/// What the pod mounts where, beside the files of the pack, `/etc/door`.
pub const ROUTES_DIR: &str = "/etc/door-routes";

/// The status listener's path for Envoy's counters, in Prometheus' format.
pub const STATUS_METRICS: &str = "/metrics";

/// The one path of the models that the router is not asked about.
const MODELS_PATH: &str = "/v1/models";
/// The two that it is, as one expression.
const ANSWER_PATHS: &str = "/v1/(chat/completions|completions)";

/// The filters of the door's listener, by the names the routes use.
const STRIP_FILTER: &str = "strip_steering_headers";
const JWT_FILTER: &str = "envoy.filters.http.jwt_authn";
const CALLERS_FILTER: &str = "callers";
const OBJECTIVE_FILTER: &str = "set_objective";
const ROUTER_FILTER: &str = "ask_router";
/// Where the token filter leaves the claims of the caller's token.
const CLAIMS: &str = "caller";
/// Where it leaves those of a run's or a session's: apart, so that a subject
/// of one issuer is never read as one of the other.
const WORKLOAD_CLAIMS: &str = "workload";
/// How long a run's or a session's token may still live, in seconds: what its
/// egress rule asks for, and the minute by which Envoy lets clocks differ.
const WORKLOAD_TOKEN_SECONDS: u32 = tenir_record::actor::ACTOR_TOKEN_SECONDS + 60;
/// The filter that writes down which task or agent calls, `<team>/<name>` as a
/// team writes it, for the refusals and the access log. Who may call is not
/// decided by it, but by the claims themselves ([`principal`]).
const NAME_FILTER: &str = "name_the_workload";
/// The header that carries the token's subject to that filter, which removes
/// it. A caller's own is dropped before, as every header of the prefix.
const SUBJECT_HEADER: &str = "tenir-door-workload";
/// Where that filter leaves the name, in Envoy's dynamic metadata.
const NAME_NAMESPACE: &str = "tenir.door.workload";
const NAME_KEY: &str = "name";
/// The certificate for [`WORKLOADS_HOST`]: its file in the pack's ConfigMap,
/// and where the pod mounts what it names.
const WORKLOADS_FILE: &str = "workloads.yaml";
pub const WORKLOADS_DIR: &str = "/run/door/workloads";
/// A route's own metadata, for the access log and the replies.
const ROUTE_METADATA: &str = door::ROUTE_METADATA;
const ROUTE_CONFIG: &str = "models";

/// What the pack and the record's `models/door/` render from.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Config {
    /// The files of the pack's own ConfigMap, mounted at
    /// `/etc/door`.
    pub files: BTreeMap<String, String>,
    /// Their digest, on the pods' template: a change of them rolls the pods.
    pub digest: String,
    /// The data of [`ROUTES_CONFIG_MAP`]: the two files, and their version
    /// under [`door::ROUTES_VERSION_KEY`].
    pub routes: BTreeMap<String, String>,
    pub routes_version: String,
    /// The namespaces whose pods may reach the door: those of the callers
    /// the models name, or named until they dropped them or were retired, and
    /// of the proofs of the versions being proven.
    pub callers: Vec<String>,
    /// The arguments and image of the key relay's container.
    pub relay: Vec<String>,
    pub relay_image: String,
    /// The keeper's namespace, which alone reaches the status listener.
    pub keeper: String,
    /// Whether a task or an agent on the platform names a model, and so
    /// whether the door has its second name.
    pub workloads: bool,
    /// The namespace of Agent Substrate, whose egress gateway may reach the
    /// door, while a task or an agent is or was a caller of some model.
    pub gateway: Option<String>,
}

/// The door's files for the platform's models. Without a `model-door`
/// component it is empty, and nothing reads it.
pub(super) fn config_of(platform: &Platform, packs: &Index) -> Config {
    if !on(platform, packs) {
        return Config::default();
    }
    let parameter = |pack: &str, name: &str| door::parameter(platform, packs, pack, name);
    let issuer =
        parameter(PACK, door::ISSUER_PARAMETER).unwrap_or_else(|| door::DEFAULT_ISSUER.into());
    let substrate = workloads_call(platform)
        .then(|| parameter("agent-substrate", "namespace").unwrap_or_else(|| "ate-system".into()));
    let mut config = config_with(
        &platform.models,
        &platform.retired_models,
        &platform.former_callers,
        &issuer,
        substrate.as_deref(),
    );
    if let Some(keeper) = parameter("tenir", "namespace") {
        config.keeper = keeper;
    }
    config.relay_image = door::tenir_image(platform, packs);
    config
}

/// Whether the platform has the door. Its removal takes its namespace first,
/// and what is in it goes in the same commit.
fn on(platform: &Platform, packs: &Index) -> bool {
    platform.components.iter().any(|c| {
        c.pack.as_str() == PACK && !packs.get(PACK).is_some_and(|pack| pack.leaves_first(c))
    })
}

/// Whether a task or an agent on the platform names a model, in the version
/// that runs or in the one being proven beside it.
fn workloads_call(platform: &Platform) -> bool {
    let tasks = platform.workloads.iter().flat_map(|w| {
        let next = w.next.as_deref().map(|n| &n.reach);
        std::iter::once(&w.reach).chain(next)
    });
    let agents = platform.agents.iter().flat_map(|a| {
        let next = a.next.as_deref().map(|n| &n.reach);
        std::iter::once(&a.reach).chain(next)
    });
    tasks.chain(agents).any(|reach| !reach.models.is_empty())
}

/// Where a pod calls `model`: the address that an OpenAI client takes as its
/// base.
pub fn address(model: &WorkloadRef) -> String {
    format!("https://{HOST}/{model}/v1")
}

/// Whose address [`workloads_address`] is, after it. The door has that name only
/// while a task or an agent on the platform names a model.
pub const WHOSE_WORKLOADS: &str = "from a task or an agent that names it under reach.models";

/// Where a task or an agent calls `model`, if one is among its `callers`.
/// Whoever is told [`address`] is told this too, so that nobody has to find out
/// which of the two is theirs.
pub fn workloads_address(callers: &[Caller], model: &WorkloadRef) -> Option<String> {
    callers
        .iter()
        .any(|caller| matches!(caller, Caller::Workload(_)))
        .then(|| address_for_workloads(model))
}

/// That address, for a task or an agent that names the model.
pub fn address_for_workloads(model: &WorkloadRef) -> String {
    format!("https://{WORKLOADS_HOST}/{model}/v1")
}

/// The rule that the egress policy of a task or an agent holds for the models
/// it names: the egress gateway puts a token for the calling run or session,
/// made for this door alone, in place of what `Authorization` holds. It is
/// [`door::egress_rule`] for another door.
pub fn egress_rule() -> Value {
    door::egress_rule_to(WORKLOADS_HOST, AUDIENCE)
}

/// Whether `host` is one of the names that rule lists, which the rule for the
/// other hosts of the same workload then leaves out ([`door::is_door_name`]).
pub fn is_workloads_name(host: &str) -> bool {
    tenir_record::agent::egress::lookup_names(WORKLOADS_HOST)
        .iter()
        .any(|name| name == host)
}

/// The version of the routes that `platform` renders, which every pod of the
/// door holds once it serves the record's models. Empty without the door.
pub fn routes_version(platform: &Platform, packs: &Index) -> String {
    config_of(platform, packs).routes_version
}

/// The door's files for these models, for the callers of those that were
/// `retired` and for the `former` callers of any, with `issuer` the API
/// server's issuer of service account tokens.
pub fn config(
    models: &[PlacedModel],
    retired: &[RetiredModel],
    former: &[FormerCaller],
    issuer: &str,
) -> Config {
    config_with(models, retired, former, issuer, None)
}

/// Those files, and with `substrate`, the namespace of Agent Substrate, what
/// tasks and agents call the door by.
pub fn config_with(
    models: &[PlacedModel],
    retired: &[RetiredModel],
    former: &[FormerCaller],
    issuer: &str,
    substrate: Option<&str>,
) -> Config {
    let mut models: Vec<&PlacedModel> = models.iter().collect();
    models.sort_by(|a, b| (&a.team, &a.name).cmp(&(&b.team, &b.name)));
    let mut retired: Vec<&RetiredModel> = retired.iter().collect();
    retired.sort_by_key(|r| r.workload());
    let render = |version: &str| {
        [
            (CLUSTERS_FILE, door::yaml(&clusters(&models, version))),
            (
                ROUTES_FILE,
                door::yaml(&routes(
                    &models,
                    &retired,
                    former,
                    version,
                    substrate.is_some(),
                )),
            ),
        ]
    };
    // The version is the digest of both as rendered with an empty mark.
    let routes_version = door::digest(&render(""));
    let mut routes: BTreeMap<String, String> = render(&routes_version)
        .into_iter()
        .map(|(name, text)| (name.to_owned(), text))
        .collect();
    routes.insert(
        door::ROUTES_VERSION_KEY.to_owned(),
        format!("{routes_version}\n"),
    );
    let mut files = vec![
        ("bootstrap.yaml", door::yaml(&bootstrap(issuer, substrate))),
        ("serving.yaml", door::yaml(&serving_certificate())),
    ];
    if substrate.is_some() {
        files.push((
            WORKLOADS_FILE,
            door::yaml(&door::secret("workloads", WORKLOADS_DIR)),
        ));
    }
    let digest = door::digest(&files);
    let mut callers: BTreeSet<String> = BTreeSet::new();
    let mut gateway = None;
    // Whoever could call a model that was retired, or that dropped them, still
    // reaches the door, which tells them so, and has no way to a model for them.
    let named = models.iter().map(|m| &m.callers);
    let named = named.chain(retired.iter().map(|r| &r.callers)).flatten();
    for caller in named.chain(former.iter().map(|f| &f.caller)) {
        match caller {
            Caller::Pod { namespace, .. } => {
                callers.insert(namespace.to_string());
            }
            Caller::Workload(_) => gateway = substrate.map(str::to_owned),
            // Only a service has such a caller: the record refuses a model's.
            Caller::Namespace(_) => {}
        }
    }
    for model in &models {
        if model.versions.iter().any(|v| proving(model, v)) {
            callers.insert(models_namespace(&model.team));
        }
    }
    Config {
        files: files
            .into_iter()
            .map(|(name, text)| (name.to_owned(), text))
            .collect(),
        digest,
        routes,
        routes_version,
        callers: callers.into_iter().collect(),
        relay: door::key_relay_args(issuer),
        relay_image: String::new(),
        keeper: "tenir-system".to_owned(),
        workloads: substrate.is_some(),
        gateway,
    }
}

/// The record's files of the door that follow its models, under
/// `models/door/`: the routes, and who may reach the door. None without the
/// `model-door` component.
pub(super) fn render(
    cluster: &Name,
    config: &Config,
    marks: &dyn Marks,
) -> Result<Generated, Vec<RenderError>> {
    let mut generated = Generated::default();
    if config.routes.is_empty() {
        return Ok(generated);
    }
    let labels =
        json!({ "app.kubernetes.io/name": SERVICE, "app.kubernetes.io/managed-by": "tenir" });
    let metadata =
        |name: &str| json!({ "name": name, "namespace": NAMESPACE, "labels": labels.clone() });
    let mut from: Vec<Value> = config
        .callers
        .iter()
        .map(|namespace| {
            json!({ "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": namespace } } })
        })
        .collect();
    // Agent Substrate's other pods have no business here.
    if let Some(substrate) = &config.gateway {
        from.push(json!({
            "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": substrate } },
            "podSelector": { "matchLabels": { "app": GATEWAY } },
        }));
    }
    let callers_header = if config.gateway.is_some() {
        format!("{CALLERS_HEADER}{GATEWAY_HEADER}")
    } else {
        CALLERS_HEADER.to_owned()
    };
    // A rule without a `from` admits everybody, so nobody is no rule.
    let ingress = if from.is_empty() {
        json!([])
    } else {
        json!([{ "from": from, "ports": [{ "protocol": "TCP", "port": 8443 }] }])
    };
    let files = [
        (
            "door/door-routes.yaml",
            ROUTES_HEADER.to_owned(),
            json!({
                "apiVersion": "v1",
                "kind": "ConfigMap",
                "metadata": metadata(ROUTES_CONFIG_MAP),
                "data": config.routes,
            }),
        ),
        (
            "door/network-policy.yaml",
            callers_header,
            json!({
                "apiVersion": "networking.k8s.io/v1",
                "kind": "NetworkPolicy",
                "metadata": metadata("door-callers"),
                "spec": {
                    "podSelector": { "matchLabels": { "app.kubernetes.io/name": SERVICE } },
                    "policyTypes": ["Ingress"],
                    "ingress": ingress,
                },
            }),
        ),
    ];
    for (path, header, object) in files {
        let Value::Object(mut object) = object else {
            unreachable!("an object is an object")
        };
        marks.mark(&mut object, 0);
        let at = |e: String| vec![RenderError::new(format!("models/{path}"), e)];
        let bytes = yaml::emit(&header, &[object]).map_err(at)?;
        generated.files.insert(
            RecordPath::Generated {
                cluster: cluster.clone(),
                tree: Tree::Models,
                file: RelPath::new(path).map_err(|e| at(e.to_string()))?,
            },
            bytes,
        );
    }
    Ok(generated)
}

const ROUTES_HEADER: &str =
    "# Generated by Tenir from the models in platform.yaml. Change the model instead of this file.
# The door's routes and clusters. Envoy takes a new version without a restart.
";
const CALLERS_HEADER: &str =
    "# Generated by Tenir from the models in platform.yaml. Change the model instead of this file.
# The namespaces whose pods may reach the door: those of the models' callers,
# those of the callers of a model that was retired, who read there that it is, those
# of the callers that a model dropped, who read there that they may not call it, and,
# while a version is being proven, of its proof. The door says which of them may
# call which model.
";
const GATEWAY_HEADER: &str =
    "# A task or an agent calls through the egress gateway of Agent Substrate.
";

/// The namespace of a team's models.
pub fn models_namespace(team: &Name) -> String {
    format!("tenir-models-{team}")
}

/// Whether the version is being proven, and so has the proof's path alone.
fn proving(model: &PlacedModel, version: &ModelVersion) -> bool {
    version.phase == ModelPhase::Proving && model.runs(version)
}

/// Whether the version's files are being fetched. The door says so of a model
/// that has no other, and has no path of its own for the version.
fn fetching(version: &ModelVersion) -> bool {
    version.phase == ModelPhase::Fetching
}

/// What a version's objects are called: `<model>-<id>`.
pub fn version_name(model: &PlacedModel, version: &ModelVersion) -> String {
    format!("{}-{}", model.name, version.id)
}

/// The Service of a version's router, in the namespace of its team's models.
pub fn router_service(model: &PlacedModel, version: &ModelVersion) -> String {
    router_of(&version_name(model, version))
}

/// What the router of the version called `version` is called.
pub fn router_of(version: &str) -> String {
    format!("{version}-router")
}

/// The headless Service of a version's pods, there too.
pub fn pods_service(model: &PlacedModel, version: &ModelVersion) -> String {
    format!("{}-pods", version_name(model, version))
}

/// The InferenceObjective of one class of a version, there too.
pub fn objective_name(model: &PlacedModel, version: &ModelVersion, class: &str) -> String {
    format!("{}-{class}", version_name(model, version))
}

fn pods_cluster_name(model: &PlacedModel, version: &ModelVersion) -> String {
    pods_cluster_of(model.team.as_str(), &version_name(model, version))
}

/// What the door calls the pods of the team's version called `version`.
pub fn pods_cluster_of(team: &str, version: &str) -> String {
    format!("{team}/{version}/pods")
}

fn router_cluster_name(model: &PlacedModel, version: &ModelVersion) -> String {
    format!("{}/{}/router", model.team, version_name(model, version))
}

/// The certificate that cert-manager keeps in the Secret the pod mounts.
fn serving_certificate() -> Value {
    let dir = door::SERVING_DIR;
    json!({
        "resources": [{
            "@type": format!("{TYPE_URL}/envoy.extensions.transport_sockets.tls.v3.Secret"),
            "name": "serving",
            "tls_certificate": {
                "certificate_chain": { "filename": format!("{dir}/tls.crt") },
                "private_key": { "filename": format!("{dir}/tls.key") },
                "watched_directory": { "path": dir },
            },
        }],
    })
}

/// A resource as a field of the bootstrap file, which names no type.
fn untyped(mut resource: Value) -> Value {
    if let Value::Object(fields) = &mut resource {
        fields.remove("@type");
    }
    resource
}

fn bootstrap(issuer: &str, substrate: Option<&str>) -> Value {
    let mut clusters = vec![
        untyped(door::key_relay_cluster()),
        untyped(door::admin_cluster()),
    ];
    if let Some(substrate) = substrate {
        let idp = format!("idp.{substrate}.svc");
        clusters.push(untyped(door::tls_cluster("idp", &idp, 443, false, false)));
    }
    json!({
        "node": { "id": ACCOUNT, "cluster": NAMESPACE },
        "admin": door::admin(),
        "layered_runtime": door::layered_runtime(),
        "dynamic_resources": { "cds_config": door::file_in(ROUTES_DIR, CLUSTERS_FILE) },
        "static_resources": {
            "listeners": [
                listener(issuer, substrate),
                untyped(door::ready_listener()),
                status_listener(),
                untyped(door::stop_listener()),
            ],
            "clusters": clusters,
        },
        "overload_manager": door::overload_manager(),
    })
}

/// The routes file, as both listeners read it.
fn routes_source() -> Value {
    json!({ "route_config_name": ROUTE_CONFIG, "config_source": door::file_in(ROUTES_DIR, ROUTES_FILE) })
}

fn removals(prefixes: &[&str], headers: &[&str]) -> Vec<Value> {
    prefixes
        .iter()
        .map(|prefix| json!({ "remove_on_match": { "key_matcher": { "prefix": prefix } } }))
        .chain(headers.iter().map(|header| json!({ "remove": header })))
        .collect()
}

/// The question to a version's router. The cluster named here is asked
/// nothing: each version names its own ([`ask_router`]).
fn question() -> Value {
    json!({
        "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.ext_proc.v3.ExternalProcessor"),
        "grpc_service": { "envoy_grpc": { "cluster_name": "key_relay" } },
        // Without its router a version still answers.
        "failure_mode_allow": true,
        // The router's answer changes the request's headers. Without
        // this the route, and the version with it, is picked again.
        "route_cache_action": "RETAIN",
        "forward_rules": { "allowed_headers": {
            "patterns": ROUTER_HEADERS.iter().map(|name| json!({ "exact": name })).collect::<Vec<_>>(),
        } },
        // Without this Envoy drops the router's choice and says
        // nothing.
        "metadata_options": { "receiving_namespaces": { "untyped": [CHOICE_NAMESPACE] } },
        "processing_mode": {
            "request_header_mode": "SEND",
            "response_header_mode": "SEND",
            "request_body_mode": "FULL_DUPLEX_STREAMED",
            "response_body_mode": "FULL_DUPLEX_STREAMED",
            "request_trailer_mode": "SEND",
            "response_trailer_mode": "SEND",
        },
    })
}

/// A filter that exists only for a request that every filter before it let
/// through. Envoy sends a reply of its own, such as a refusal, back through
/// all the filters, also those that never saw the request. The question would
/// then open a stream to the router for the reply alone, so whoever reaches the
/// door could load a model's router and spoil its numbers with calls that are
/// refused.
///
/// The filter is made when its match on the request's path succeeds. Each route
/// that asks a router begins with `/`, so each of its requests matches; one that
/// did not would get any ready pod, and no word of it. A reply to a request that
/// did not come this far has no request headers to match on. The answers to the
/// requests that did, the door's own among them, pass through the filter as they
/// would without this.
fn once_a_request_came_through(name: &str, filter: Value) -> Value {
    json!({
        "@type": format!("{TYPE_URL}/envoy.extensions.common.matching.v3.ExtensionWithMatcher"),
        "extension_config": {
            "name": "composite",
            "typed_config": { "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.composite.v3.Composite") },
        },
        "xds_matcher": { "matcher_tree": {
            "input": {
                "name": "path",
                "typed_config": {
                    "@type": format!("{TYPE_URL}/envoy.type.matcher.v3.HttpRequestHeaderMatchInput"),
                    "header_name": ":path",
                },
            },
            "prefix_match_map": { "map": { "/": { "action": {
                "name": name,
                "typed_config": {
                    "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.composite.v3.ExecuteFilterAction"),
                    "typed_config": { "name": name, "typed_config": filter },
                },
            } } } },
        } },
    })
}

/// The filter that writes down which task or agent calls ([`NAME_FILTER`]). A
/// subject that is of neither stays as it is, and is nobody's name.
fn name_filter() -> Value {
    let suffixes = tenir_record::actor::CALLS_MODELS;
    json!({
        "name": NAME_FILTER,
        "typed_config": {
            "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.header_to_metadata.v3.Config"),
            "request_rules": [{
                "header": SUBJECT_HEADER,
                "on_header_present": {
                    "metadata_namespace": NAME_NAMESPACE,
                    "key": NAME_KEY,
                    "type": "STRING",
                    "regex_value_rewrite": {
                        "pattern": { "regex": format!("^actor/([a-z0-9-]+)/([a-z0-9-]+)--{suffixes}$") },
                        "substitution": "\\1/\\2",
                    },
                },
                "remove": true,
            }],
        },
    })
}

/// The token filter's reading of a run's or a session's token.
fn workload_provider(substrate: &str) -> Value {
    let mut provider = door::actor_provider(substrate, AUDIENCE, WORKLOAD_CLAIMS);
    provider["max_lifetime"] = json!(format!("{WORKLOAD_TOKEN_SECONDS}s"));
    provider["claim_to_headers"] = json!([{ "header_name": SUBJECT_HEADER, "claim_name": "sub" }]);
    provider
}

/// The door's own listener.
fn listener(issuer: &str, substrate: Option<&str>) -> Value {
    // What a caller sent that steers the router, says where it calls from, or
    // carries a credential the door does not read.
    let mut edge = removals(STEERING_PREFIXES, STEERING_HEADERS);
    edge.extend(removals(&[], door::CALLER_ADDRESS));
    edge.extend(removals(&[], &["x-request-id", door::COOKIE]));
    let mut providers = json!({ "kubernetes": {
        "issuer": issuer,
        "audiences": [AUDIENCE],
        "from_headers": door::bearer(),
        "forward": false,
        "payload_in_metadata": CLAIMS,
        "remote_jwks": {
            "http_uri": {
                "uri": format!("http://127.0.0.1:{}{}", door::KEY_RELAY_PORT, door::KEY_RELAY_PATH),
                "cluster": "key_relay",
                "timeout": "5s",
            },
            "cache_duration": "300s",
        },
    } });
    let mut requires = json!({ "provider_name": "kubernetes" });
    let mut certificates = vec![
        json!({ "name": "serving", "sds_config": door::file_in(door::CONFIG_DIR, "serving.yaml") }),
    ];
    if let Some(substrate) = substrate {
        providers["workload"] = workload_provider(substrate);
        requires = json!({ "requires_any": { "requirements": [
            { "provider_name": "kubernetes" },
            { "provider_name": "workload" },
        ] } });
        // The second one names every Service in front of the pods, HOST among
        // them. For a name that two have, Envoy shows the first.
        certificates.push(json!({
            "name": "workloads",
            "sds_config": door::file_in(door::CONFIG_DIR, WORKLOADS_FILE),
        }));
    }
    let mut filters = vec![
        // The first filter is the last to see an answer. The connection
        // manager adds headers of its own after the early mutation above, and
        // the router's answer names pods and how it chose.
        json!({
            "name": STRIP_FILTER,
            "typed_config": {
                "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.header_mutation.v3.HeaderMutation"),
                "mutations": {
                    "request_mutations": removals(STEERING_PREFIXES, &[]),
                    "query_parameter_mutations": [{ "remove": door::TOKEN_QUERY }],
                    "response_mutations": removals(
                        STEERING_PREFIXES,
                        &["x-went-into-resp-headers", door::SET_COOKIE],
                    ),
                },
            },
        }),
        json!({
            "name": JWT_FILTER,
            "typed_config": {
                "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.jwt_authn.v3.JwtAuthentication"),
                "providers": providers,
                "rules": [{ "match": { "prefix": "/" }, "requires": requires }],
            },
        }),
        // With no policy the filter refuses every request, so a route that
        // names no caller lets nobody through.
        json!({
            "name": CALLERS_FILTER,
            "typed_config": {
                "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.rbac.v3.RBAC"),
                "rules": { "action": "ALLOW" },
            },
        }),
        json!({
            "name": OBJECTIVE_FILTER,
            "typed_config": {
                "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.header_mutation.v3.HeaderMutation"),
            },
        }),
        // Off until the version a route picked turns it on, with its own
        // router.
        json!({
            "name": ROUTER_FILTER,
            "disabled": true,
            "typed_config": once_a_request_came_through(ROUTER_FILTER, question()),
        }),
        door::router_filter(),
    ];
    if substrate.is_some() {
        // After the token filter, which is the second.
        filters.insert(2, name_filter());
    }
    json!({
        "name": LISTENER,
        "address": { "socket_address": { "address": "0.0.0.0", "port_value": 8443 } },
        // The listener that the pod's stop drains, and the only one.
        "traffic_direction": "INBOUND",
        "filter_chains": [{
            "transport_socket_connect_timeout": door::HANDSHAKE_WITHIN,
            "transport_socket": {
                "name": "envoy.transport_sockets.tls",
                "typed_config": {
                    "@type": format!("{TYPE_URL}/envoy.extensions.transport_sockets.tls.v3.DownstreamTlsContext"),
                    "common_tls_context": {
                        "alpn_protocols": ["h2", "http/1.1"],
                        "tls_certificate_sds_secret_configs": certificates,
                    },
                },
            },
            "filters": [{
                "name": "envoy.filters.network.http_connection_manager",
                "typed_config": {
                    "@type": format!("{TYPE_URL}/envoy.extensions.filters.network.http_connection_manager.v3.HttpConnectionManager"),
                    // The pod's stop reads this listener's count of requests
                    // in flight by this name.
                    "stat_prefix": LISTENER,
                    "codec_type": "AUTO",
                    "stream_idle_timeout": IDLE_ANSWER,
                    "request_headers_timeout": door::REQUEST_HEADERS_WITHIN,
                    "http2_protocol_options": {
                        "max_concurrent_streams": door::STREAMS_PER_CONNECTION,
                        "initial_stream_window_size": STREAM_WINDOW_BYTES,
                        "initial_connection_window_size": CONNECTION_WINDOW_BYTES,
                    },
                    "use_remote_address": true,
                    "xff_num_trusted_hops": 0,
                    "internal_address_config": { "unix_sockets": false, "cidr_ranges": [{ "address_prefix": "255.255.255.255", "prefix_len": 32 }] },
                    "generate_request_id": true,
                    "preserve_external_request_id": false,
                    "common_http_protocol_options": {
                        "headers_with_underscores_action": "REJECT_REQUEST",
                        "idle_timeout": door::IDLE_CONNECTION,
                    },
                    "early_header_mutation_extensions": door::early_mutation(edge),
                    "normalize_path": true,
                    "merge_slashes": true,
                    "path_with_escaped_slashes_action": "REJECT_REQUEST",
                    "rds": routes_source(),
                    "local_reply_config": replies(substrate.is_some()),
                    "access_log": access_log(substrate.is_some()),
                    "http_filters": filters,
                },
            }],
        }],
    })
}

/// One line for each request, with what says how it went and nothing of what
/// it asked: no path, no header a caller wrote as it likes, no body.
fn access_log(workloads: bool) -> Value {
    let mut log = json!([{
        "name": "envoy.access_loggers.file",
        "typed_config": {
            "@type": format!("{TYPE_URL}/envoy.extensions.access_loggers.file.v3.FileAccessLog"),
            "path": "/dev/stdout",
            "log_format": { "json_format": {
                "at": "%START_TIME%",
                "id": "%REQ(X-REQUEST-ID)%",
                "model": format!("%METADATA(ROUTE:{ROUTE_METADATA}:model)%"),
                "class": format!("%METADATA(ROUTE:{ROUTE_METADATA}:class)%"),
                "objective": format!("%REQ({OBJECTIVE_HEADER})%"),
                "caller": caller(),
                "code": "%RESPONSE_CODE%",
                "flags": "%RESPONSE_FLAGS%",
                "details": "%RESPONSE_CODE_DETAILS%",
                "cluster": "%UPSTREAM_CLUSTER%",
                "picked": format!("%DYNAMIC_METADATA({CHOICE_NAMESPACE}:{CHOICE_KEY})%"),
                "pod": "%UPSTREAM_HOST%",
                "attempts": "%UPSTREAM_REQUEST_ATTEMPT_COUNT%",
                "firstByteMs": "%RESPONSE_DURATION%",
                "ms": "%DURATION%",
                "bytesIn": "%BYTES_RECEIVED%",
                "bytesOut": "%BYTES_SENT%",
            } },
        },
    }]);
    if workloads {
        // A task or an agent, and its run or session.
        let line = &mut log[0]["typed_config"]["log_format"]["json_format"];
        line["workload"] = workload_name().into();
        line["actor"] = format!("%DYNAMIC_METADATA({JWT_FILTER}:{WORKLOAD_CLAIMS}:sub)%").into();
    }
    log
}

/// The task or the agent that calls, as a team writes it, `<team>/<name>`.
fn workload_name() -> String {
    format!("%DYNAMIC_METADATA({NAME_NAMESPACE}:{NAME_KEY})%")
}

/// The caller as its token names it, `system:serviceaccount:<ns>:<account>`.
fn caller() -> String {
    format!("%DYNAMIC_METADATA({JWT_FILTER}:{CLAIMS}:sub)%")
}

/// A refusal in the form that OpenAI's clients read.
fn openai(message: &str, kind: &str, code: &str) -> Value {
    json!({ "json_format": { "error": {
        "message": message,
        "type": kind,
        "param": null,
        "code": code,
    } } })
}

/// What a caller reads when the door has no answer of a model for it. Envoy
/// takes the first mapper that matches. An answer that a pod gave is no reply
/// of the door's, whatever its status, and passes as it is; so does a
/// streamed answer that breaks, whose status the caller has already.
fn replies(workloads: bool) -> Value {
    let when = |expression: &str| {
        json!({ "extension_filter": {
            "name": "envoy.access_loggers.extension_filters.cel",
            "typed_config": {
                "@type": format!("{TYPE_URL}/envoy.extensions.access_loggers.filters.cel.v3.ExpressionFilter"),
                "expression": expression,
            },
        } })
    };
    let retry_after = |seconds: u32| json!([{ "header": { "key": "retry-after", "value": seconds.to_string() } }]);
    let refused = |caller: &str| {
        openai(
            &format!(
                "The door sees you as {caller}, which may not call this path. %METADATA(ROUTE:{ROUTE_METADATA}:refused)%"
            ),
            "permission_error",
            "caller_not_allowed",
        )
    };
    let refusal = "response.code_details.startsWith('rbac_access_denied')";
    let mut no_token = format!(
        "The request has no valid token. Send the header Authorization: Bearer <token>, with a token of your pod's service account made for the audience {AUDIENCE}."
    );
    if workloads {
        no_token.push_str(&format!(
            " A task or an agent calls https://{WORKLOADS_HOST} instead, and sends that header with any value after Bearer."
        ));
    }
    let mut replies = json!({
        "mappers": [
            {
                "filter": when("response.code_details.startsWith('jwt_authn_access_denied') && response.code_details.contains('Jwks_remote_fetch')"),
                "status_code": 503,
                "headers_to_add": retry_after(5),
                "body_format_override": openai(
                    "The door cannot check tokens right now, because it cannot read the cluster's signing keys. Send the request again in a few seconds.",
                    "server_error",
                    "tokens_not_checked",
                ),
            },
            {
                "filter": when("response.code_details.startsWith('jwt_authn_access_denied')"),
                "status_code": 401,
                "body_format_override": openai(
                    &no_token,
                    "authentication_error",
                    "invalid_token",
                ),
            },
            {
                "filter": when(refusal),
                "status_code": 403,
                "body_format_override": refused(&caller()),
            },
            {
                "filter": when("response.code == 429"),
                "headers_to_add": retry_after(30),
                "body_format_override": openai(
                    "The model has no room for this request right now. It refuses batch work first, so that its other classes are served. Send the request again later.",
                    "rate_limit_error",
                    "model_full",
                ),
            },
            {
                "filter": when("response.code_details == 'overload'"),
                "status_code": 503,
                "headers_to_add": retry_after(5),
                "body_format_override": openai(
                    "The door is short of memory and takes no new request right now. Send the request again in a few seconds.",
                    "server_error",
                    "door_overloaded",
                ),
            },
            {
                "filter": when("response.code_details == 'stream_idle_timeout'"),
                "body_format_override": openai(
                    "Nothing came for 10 minutes, from you or from the model, so the door gave up. Send the request again, or ask for a shorter answer.",
                    "server_error",
                    "no_answer_in_time",
                ),
            },
            {
                "filter": when("response.code >= 500"),
                "status_code": 503,
                "headers_to_add": retry_after(5),
                "body_format_override": openai(
                    "No pod of the model can take this request right now. Send the request again in a few seconds.",
                    "server_error",
                    "no_pod_ready",
                ),
            },
            // Envoy refuses these before it reads a route, with no words.
            {
                "filter": when("response.code_details in ['path_normalization_failed', 'upgrade_failed']"),
                "body_format_override": openai(
                    "The door does not take a request of this form. Send it with no escaped slash in the path and no Upgrade header.",
                    "invalid_request_error",
                    "request_refused",
                ),
            },
            {
                "filter": when("response.code_details == 'direct_response'"),
                "body_format_override": openai(
                    "%LOCAL_REPLY_BODY%",
                    "invalid_request_error",
                    &format!("%METADATA(ROUTE:{ROUTE_METADATA}:code)%"),
                ),
            },
        ],
        "body_format": openai("%LOCAL_REPLY_BODY%", "invalid_request_error", "request_refused"),
    });
    if workloads && let Some(mappers) = replies["mappers"].as_array_mut() {
        // Before the refusal of a pod, which has no name here.
        let named = json!({ "metadata_filter": {
            "matcher": {
                "filter": NAME_NAMESPACE,
                "path": [{ "key": NAME_KEY }],
                "value": { "present_match": true },
            },
            "match_if_key_not_found": false,
        } });
        mappers.insert(
            0,
            json!({
                "filter": { "and_filter": { "filters": [when(refusal), named] } },
                "status_code": 403,
                "body_format_override": refused(&workload_name()),
            }),
        );
    }
    replies
}

/// The status listener, for the keeper alone: the routes file's status
/// routes, which want the header that this listener alone sets.
fn status_listener() -> Value {
    json!({
        "name": "status",
        "address": { "socket_address": { "address": "0.0.0.0", "port_value": door::STATUS_PORT } },
        "ignore_global_conn_limit": true,
        "bypass_overload_manager": true,
        "filter_chains": [{
            "filters": [{
                "name": "envoy.filters.network.http_connection_manager",
                "typed_config": {
                    "@type": format!("{TYPE_URL}/envoy.extensions.filters.network.http_connection_manager.v3.HttpConnectionManager"),
                    "stat_prefix": "status",
                    "codec_type": "AUTO",
                    "early_header_mutation_extensions": door::early_mutation(vec![json!({ "append": {
                        "header": { "key": door::STATUS_HEADER, "value": "status" },
                        "append_action": "OVERWRITE_IF_EXISTS_OR_ADD",
                    } })]),
                    "rds": routes_source(),
                    "http_filters": [door::router_filter()],
                },
            }],
        }],
    })
}

/// The status listener's routes. `/routes/<version>` answers 200 only when
/// this pod's Envoy holds the routes and the marked cluster of that version;
/// [`door::STATUS_LOADED`] says which clusters file it applied whole. The
/// listeners are the bootstrap's, so they have no version of their own.
fn status_routes(version: &str) -> Vec<Value> {
    // `:path` holds the query, so a path with one takes no route here.
    let only = |path: &str| {
        json!({
            "path": path,
            "headers": [
                { "name": door::STATUS_HEADER, "present_match": true },
                { "name": ":path", "string_match": { "exact": path } },
                { "name": ":method", "string_match": { "exact": "GET" } },
            ],
        })
    };
    let to = |path: &str, cluster: &str, at: &str| {
        json!({
            "match": only(path),
            "route": { "cluster": cluster, "prefix_rewrite": at, "timeout": "5s" },
        })
    };
    vec![
        to(
            &format!("{}{version}", door::STATUS_ROUTES),
            &door::version_cluster(version),
            door::READY_PATH,
        ),
        to(
            door::STATUS_LOADED,
            door::ADMIN_CLUSTER,
            door::LOADED_ADMIN_PATH,
        ),
        to(door::STATUS_POD_KEYS, "key_relay", door::KEY_RELAY_PATH),
        to(
            STATUS_METRICS,
            door::ADMIN_CLUSTER,
            "/stats/prometheus?usedonly",
        ),
        json!({
            "match": { "prefix": "/", "headers": [{ "name": door::STATUS_HEADER, "present_match": true }] },
            "direct_response": { "status": 404, "body": { "inline_string": "not these routes\n" } },
        }),
    ]
}

fn routes(
    models: &[&PlacedModel],
    retired: &[&RetiredModel],
    former: &[FormerCaller],
    version: &str,
    workloads: bool,
) -> Value {
    let mut all = status_routes(version);
    for model in models {
        let dropped = former.iter().filter(|f| f.workload() == model.workload());
        let dropped: Vec<Value> = dropped
            .filter_map(|f| principal(&f.caller, workloads))
            .collect();
        let routes = model_routes(model, workloads).into_iter();
        all.extend(routes.map(|route| without(route, model, &dropped, workloads)));
    }
    all.extend(retired.iter().map(|model| retired_route(model)));
    let theirs = if workloads {
        format!(", and for a task or an agent https://{WORKLOADS_HOST}/<team>/<model>/v1")
    } else {
        String::new()
    };
    all.push(no_answer(
        json!({ "prefix": "/" }),
        "none",
        "model_not_found",
        &format!("The door knows no model at this address: the name is wrong, or the model was retired. A model's address is https://{HOST}/<team>/<model>/v1{theirs}."),
    ));
    json!({
        "version_info": version,
        "resources": [{
            "@type": format!("{TYPE_URL}/envoy.config.route.v3.RouteConfiguration"),
            "name": ROUTE_CONFIG,
            "virtual_hosts": [{
                "name": "models",
                "domains": ["*"],
                "request_body_buffer_limit": KEPT_BODY_BYTES,
                "routes": all,
            }],
            // The token filter removes the token it verified, and this any
            // other credential, whatever a filter did before.
            "request_headers_to_remove": door::KEPT_FROM_UPSTREAM,
        }],
    })
}

/// A route that answers 404 itself, to every caller with a valid token.
fn no_answer(matched: Value, model: &str, code: &str, sentence: &str) -> Value {
    json!({
        "match": matched,
        "direct_response": { "status": 404, "body": { "inline_string": sentence } },
        "metadata": metadata(&[("model", model), ("class", "none"), ("code", code)]),
        "typed_per_filter_config": { CALLERS_FILTER: allow(vec![json!({ "any": true })]) },
    })
}

fn metadata(fields: &[(&str, &str)]) -> Value {
    let fields: Map<String, Value> = fields
        .iter()
        .map(|(key, value)| ((*key).to_owned(), Value::from(*value)))
        .collect();
    json!({ "filter_metadata": { ROUTE_METADATA: fields } })
}

/// A route's own callers. An empty list admits nobody.
fn allow(principals: Vec<Value>) -> Value {
    let policies = if principals.is_empty() {
        json!({})
    } else {
        json!({ "callers": { "permissions": [{ "any": true }], "principals": principals } })
    };
    json!({
        "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.rbac.v3.RBACPerRoute"),
        "rbac": { "rules": { "action": "ALLOW", "policies": policies } },
    })
}

/// The token of one service account, by its subject.
fn account(namespace: &str, account: &str) -> Value {
    json!({ "metadata": {
        "filter": JWT_FILTER,
        "path": [{ "key": CLAIMS }, { "key": "sub" }],
        "value": { "string_match": { "exact": format!("system:serviceaccount:{namespace}:{account}") } },
    } })
}

/// The token of a caller. The API server signs none for a task or an agent:
/// Agent Substrate does, and where the door does not take its tokens
/// (`workloads` is false) such a caller has none. The subject of such a token
/// is the run or the session, `actor/<team>/<name>--<suffix>`, and only the
/// suffixes that Tenir gives those that call a model count
/// ([`tenir_record::actor::CALLS_MODELS`]).
fn principal(caller: &Caller, workloads: bool) -> Option<Value> {
    match caller {
        Caller::Pod {
            namespace,
            account: name,
        } => Some(account(namespace.as_str(), name)),
        Caller::Workload(workload) => workloads.then(|| {
            let subject = format!(
                "actor/{}/{}--{}",
                door::literal(workload.team.as_str()),
                door::literal(workload.name.as_str()),
                tenir_record::actor::CALLS_MODELS
            );
            json!({ "metadata": {
                "filter": JWT_FILTER,
                "path": [{ "key": WORKLOAD_CLAIMS }, { "key": "sub" }],
                "value": { "string_match": { "safe_regex": { "regex": subject } } },
            } })
        }),
        // No token names a namespace alone.
        Caller::Namespace(_) => None,
    }
}

/// What a caller of the model has to do that is none of its callers.
fn ask_the_team(model: &PlacedModel, workloads: bool) -> String {
    let theirs = if workloads {
        ", or as <team>/<name> for a task or an agent"
    } else {
        ""
    };
    format!(
        "Ask the team {} to add you to the callers of {}, as pod:<namespace>/<service account>{theirs}.",
        model.team, model.name
    )
}

/// A route of the model that the callers it `dropped` read nothing from but
/// that they are none of its callers. A route to its pods refuses them by its
/// own list; one that the door answers itself admits everybody else.
fn without(mut route: Value, model: &PlacedModel, dropped: &[Value], workloads: bool) -> Value {
    if !dropped.is_empty() && route.get("direct_response").is_some() {
        route["typed_per_filter_config"][CALLERS_FILTER] =
            allow(vec![json!({ "not_id": { "or_ids": { "ids": dropped } } })]);
        route["metadata"]["filter_metadata"][ROUTE_METADATA]["refused"] =
            ask_the_team(model, workloads).into();
    }
    route
}

/// The routes of one model: those of each version that is being proven, for
/// its proof alone, then the callers'.
fn model_routes(model: &PlacedModel, workloads: bool) -> Vec<Value> {
    let (team, name) = (&model.team, &model.name);
    let mut routes = Vec::new();
    for version in model.versions.iter().filter(|v| proving(model, v)) {
        routes.extend(answers(&Answers {
            model,
            at: format!("{team}/{name}@{}", version.id),
            versions: vec![(version, 1)],
            classes: model.classes_for(version),
            principals: vec![account(&models_namespace(team), PROOF_ACCOUNT)],
            refused: format!(
                "Only the proof of version {} may. The model's callers use /{team}/{name}/v1, once a version of it serves.",
                version.id
            ),
        }));
    }
    let at = format!("{team}/{name}");
    let serving: Vec<_> = model
        .versions
        .iter()
        .filter(|v| v.weight > 0)
        .map(|v| (v, v.weight))
        .collect();
    if serving.is_empty() {
        let (code, sentence) = if model.versions.iter().any(|v| proving(model, v)) {
            (
                "model_being_proven",
                format!(
                    "The model {at} is still being proven, and serves nobody yet. Its address answers once its first version is accepted."
                ),
            )
        } else if model.versions.iter().any(fetching) {
            // For those hours it is not true that it is being proven.
            (
                "model_being_proven",
                format!(
                    "The model {at} serves nobody yet: its files are still being fetched, which can take hours, and its first version is proven after that. Its address answers once that version has passed its proof. The team {team} sees in `tenir status` how far the files are, and what stops them if something does."
                ),
            )
        } else if model.stopped {
            // Nor is it now, and the callers cannot see why. They read the same
            // while the team is asked and once it left the server stopped.
            (
                "model_being_proven",
                format!(
                    "The model {at} serves nobody yet: its server is stopped, since it did not come up or its proof did not let its callers in. Its address answers once a version of it has passed its proof. The team {team} sees in `tenir status` what went wrong and how it goes on."
                ),
            )
        } else {
            (
                "model_retired",
                format!(
                    "The model {at} was retired. Ask the team {team} which model takes its place."
                ),
            )
        };
        routes.push(no_answer(
            json!({ "path_separated_prefix": format!("/{at}") }),
            &at,
            code,
            &sentence,
        ));
        return routes;
    }
    routes.extend(answers(&Answers {
        model,
        principals: model
            .callers
            .iter()
            .filter_map(|caller| principal(caller, workloads))
            .collect(),
        refused: ask_the_team(model, workloads),
        at,
        classes: &model.classes,
        versions: serving,
    }));
    routes
}

/// What the address of a model that was retired answers, and those of its
/// versions: when it was, and whom to ask.
fn retired_route(model: &RetiredModel) -> Value {
    let RetiredModel {
        team,
        name,
        retired,
        callers: _,
    } = model;
    let at = format!("{team}/{name}");
    no_answer(
        json!({ "safe_regex": { "regex": format!("/{}(@[^/]*)?(/.*)?", door::literal(&at)) } }),
        &at,
        "model_retired",
        &format!(
            "The model {at} was retired on {}: ask the team {team} which model takes its place.",
            retired.as_str()
        ),
    )
}

/// One address of a model, and who may call which versions there.
struct Answers<'a> {
    model: &'a PlacedModel,
    /// The path before `/v1`, without its first slash.
    at: String,
    /// The versions, each with its weight.
    versions: Vec<(&'a ModelVersion, u32)>,
    /// The classes that a call may name.
    classes: &'a [PlacedClass],
    principals: Vec<Value>,
    /// What to do, for a caller that is not one of these.
    refused: String,
}

/// The routes of one address: a request of a class the model has, one that
/// names no class, one of a class the model does not have, the list of
/// models, and everything else under the address.
fn answers(answers: &Answers) -> Vec<Value> {
    let Answers {
        model,
        at,
        versions,
        classes,
        principals,
        refused,
    } = answers;
    let about = |class: &str| {
        metadata(&[
            ("model", at.as_str()),
            ("class", class),
            ("refused", refused.as_str()),
        ])
    };
    let route = |clusters: Vec<Value>| {
        json!({
            "weighted_clusters": { "clusters": clusters },
            // The path as the model's server knows it.
            "regex_rewrite": { "pattern": { "regex": "^/[^/]+/[^/]+/v1/" }, "substitution": "/v1/" },
            "timeout": "0s",
            "idle_timeout": IDLE_ANSWER,
            // A pod that takes no connection, or whose connection ends before
            // anything of the request went out: the request goes to another
            // one, and no pod reads it twice. Envoy draws a
            // pod, draws again when it is one that was tried, and after so
            // many draws takes the last whatever it is. It draws the pod with
            // the fewest requests of two, which is the dead one three times in
            // four when a version has two pods: with a handful of draws, up to
            // one such request in thirty went to it on every try.
            "retry_policy": {
                "retry_on": "connect-failure,refused-stream,reset-before-request",
                "num_retries": 2,
                "host_selection_retry_max_attempts": 64,
                "retry_host_predicate": [{
                    "name": "envoy.retry_host_predicates.previous_hosts",
                    "typed_config": { "@type": format!("{TYPE_URL}/envoy.extensions.retry.host.previous_hosts.v3.PreviousHostsPredicate") },
                }],
            },
        })
    };
    let asked = |class: &str, headers: Value, objective: bool| {
        let clusters = versions
            .iter()
            .map(|(version, weight)| {
                let mut filters = json!({ ROUTER_FILTER: ask_router(model, version) });
                if objective {
                    filters[OBJECTIVE_FILTER] = set_objective(model, version);
                }
                json!({
                    "name": pods_cluster_name(model, version),
                    "weight": weight,
                    "typed_per_filter_config": filters,
                })
            })
            .collect();
        json!({
            "name": format!("{at} {class}"),
            "match": {
                "safe_regex": { "regex": format!("/{}{ANSWER_PATHS}", door::literal(at)) },
                "headers": headers,
            },
            "route": route(clusters),
            // Envoy counts each of the three apart, under this name.
            "stat_prefix": format!("{at}/{class}"),
            "metadata": about(class),
            "typed_per_filter_config": { CALLERS_FILTER: allow(principals.clone()) },
        })
    };
    let classes: Vec<String> = classes
        .iter()
        .map(|class| door::literal(class.name.as_str()))
        .collect();
    let mut routes = Vec::new();
    if !classes.is_empty() {
        routes.push(asked(
            "named",
            json!([{ "name": CLASS_HEADER, "string_match": { "safe_regex": { "regex": classes.join("|") } } }]),
            true,
        ));
    }
    routes.extend([
        asked(
            "none",
            json!([{ "name": CLASS_HEADER, "present_match": false }]),
            false,
        ),
        asked("unknown", json!([]), false),
        json!({
            "name": format!("{at} models"),
            "match": { "path": format!("/{at}{MODELS_PATH}") },
            "route": route(
                versions
                    .iter()
                    .map(|(version, weight)| json!({ "name": pods_cluster_name(model, version), "weight": weight }))
                    .collect(),
            ),
            "metadata": about("none"),
            "typed_per_filter_config": { CALLERS_FILTER: allow(principals.clone()) },
        }),
        no_answer(
            json!({ "path_separated_prefix": format!("/{at}") }),
            at,
            "unknown_path",
            &format!("The model {at} answers on /{at}/v1/chat/completions, /{at}/v1/completions and /{at}/v1/models, and on no other path."),
        ),
    ]);
    routes
}

/// Turns on the question to the version's own router.
fn ask_router(model: &PlacedModel, version: &ModelVersion) -> Value {
    json!({
        "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.ext_proc.v3.ExtProcPerRoute"),
        "overrides": { "grpc_service": { "envoy_grpc": {
            "cluster_name": router_cluster_name(model, version),
            "authority": format!("{}:{ROUTER_PORT}", router_host(model, version)),
        } } },
    })
}

/// The objective of the request's class for this version. The route matched
/// the class against those that the address knows, so the name is one that
/// exists. While the callers move to a version with other classes, a class
/// that this version does not have is of no objective of its router, which
/// then gives the request the priority of one that names none.
fn set_objective(model: &PlacedModel, version: &ModelVersion) -> Value {
    json!({
        "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.header_mutation.v3.HeaderMutationPerRoute"),
        "mutations": { "request_mutations": [{ "append": {
            "header": {
                "key": OBJECTIVE_HEADER,
                "value": objective_name(model, version, &format!("%REQ({CLASS_HEADER})%")),
            },
            "append_action": "OVERWRITE_IF_EXISTS_OR_ADD",
        } }] },
    })
}

fn router_host(model: &PlacedModel, version: &ModelVersion) -> String {
    format!(
        "{}.{}.svc",
        router_service(model, version),
        models_namespace(&model.team)
    )
}

/// The clusters: each version's pods and its router, for as long as the
/// record holds the version, since a version that takes no new request may
/// still be answering old ones. One whose files are fetched has neither yet.
fn clusters(models: &[&PlacedModel], version: &str) -> Value {
    let mut resources = vec![door::marked_cluster(version)];
    for model in models {
        for version in model.versions.iter().filter(|v| model.runs(v)) {
            resources.push(pods_cluster(model, version));
            resources.push(router_cluster(model, version));
        }
    }
    json!({ "version_info": version, "resources": resources })
}

/// A cluster of every address that a Service without one of its own names.
fn named_cluster(name: &str, endpoint: Value) -> Value {
    let limits = |priority: &str| {
        json!({
            "priority": priority,
            "max_connections": UPSTREAM_LIMIT,
            "max_pending_requests": UPSTREAM_LIMIT,
            "max_requests": UPSTREAM_LIMIT,
            "max_retries": UPSTREAM_LIMIT,
        })
    };
    json!({
        "@type": format!("{TYPE_URL}/envoy.config.cluster.v3.Cluster"),
        "name": name,
        "type": "STRICT_DNS",
        "dns_refresh_rate": DNS_REFRESH,
        "circuit_breakers": { "thresholds": [limits("DEFAULT")] },
        "load_assignment": {
            "cluster_name": name,
            "endpoints": [{ "lb_endpoints": [{ "endpoint": endpoint }] }],
        },
    })
}

/// A version's pods: the one its router chose, or, without a choice, the one
/// with the fewest requests of two.
fn pods_cluster(model: &PlacedModel, version: &ModelVersion) -> Value {
    let host = format!(
        "{}.{}.svc",
        pods_service(model, version),
        models_namespace(&model.team)
    );
    let mut cluster = named_cluster(
        &pods_cluster_name(model, version),
        json!({ "address": { "socket_address": { "address": host, "port_value": POD_PORT } } }),
    );
    cluster["connect_timeout"] = json!("2s");
    // A node that is gone closes nothing, and an answer may be silent for
    // minutes: the kernel asks for the peer meanwhile.
    cluster["upstream_connection_options"] = json!({
        "tcp_keepalive": { "keepalive_time": 30, "keepalive_interval": 10, "keepalive_probes": 3 },
    });
    cluster["typed_extension_protocol_options"] = json!({
        "envoy.extensions.upstreams.http.v3.HttpProtocolOptions": {
            "@type": format!("{TYPE_URL}/envoy.extensions.upstreams.http.v3.HttpProtocolOptions"),
            "common_http_protocol_options": { "idle_timeout": POD_IDLE_CONNECTION },
            "explicit_http_config": { "http_protocol_options": {} },
        },
    });
    cluster["load_balancing_policy"] = json!({ "policies": [{ "typed_extension_config": {
        "name": "envoy.load_balancing_policies.override_host",
        "typed_config": {
            "@type": format!("{TYPE_URL}/envoy.extensions.load_balancing_policies.override_host.v3.OverrideHost"),
            "override_host_sources": [
                { "metadata": { "key": CHOICE_NAMESPACE, "path": [{ "key": CHOICE_KEY }] } },
            ],
            "fallback_policy": { "policies": [{ "typed_extension_config": {
                "name": "envoy.load_balancing_policies.least_request",
                "typed_config": { "@type": format!("{TYPE_URL}/envoy.extensions.load_balancing_policies.least_request.v3.LeastRequest") },
            } }] },
        },
    } }] });
    cluster
}

/// A version's router.
fn router_cluster(model: &PlacedModel, version: &ModelVersion) -> Value {
    let name = router_cluster_name(model, version);
    let mut cluster = named_cluster(
        &name,
        json!({
            "address": { "socket_address": { "address": router_host(model, version), "port_value": ROUTER_PORT } },
            "health_check_config": { "port_value": ROUTER_HEALTH_PORT },
        }),
    );
    cluster["connect_timeout"] = json!("0.5s");
    // With every router of the version unhealthy, Envoy would ask them all
    // the same. Here it asks none, and any ready pod answers.
    cluster["common_lb_config"] = json!({ "healthy_panic_threshold": { "value": 0.0 } });
    // A router that is gone refuses its connections at once. The first one
    // refused takes it out, before the next health check does, and that check
    // brings it back: a request that is on its way to the router when the
    // connection fails cannot go on without it.
    cluster["outlier_detection"] = json!({
        "split_external_local_origin_errors": true,
        "consecutive_local_origin_failure": 1,
        "enforcing_consecutive_local_origin_failure": 100,
        "enforcing_local_origin_success_rate": 0,
        "enforcing_consecutive_5xx": 0,
        "enforcing_consecutive_gateway_failure": 0,
        "enforcing_success_rate": 0,
        "interval": "1s",
        "base_ejection_time": "2s",
        "max_ejection_time": "2s",
        "max_ejection_percent": 100,
    });
    // A node that is gone answers nothing, the kernel's own questions included.
    cluster["upstream_connection_options"] = json!({
        "tcp_keepalive": { "keepalive_time": 5, "keepalive_interval": 2, "keepalive_probes": 3 },
    });
    cluster["typed_extension_protocol_options"] = json!({
        "envoy.extensions.upstreams.http.v3.HttpProtocolOptions": {
            "@type": format!("{TYPE_URL}/envoy.extensions.upstreams.http.v3.HttpProtocolOptions"),
            "common_http_protocol_options": { "idle_timeout": ROUTER_IDLE_CONNECTION },
            "explicit_http_config": { "http2_protocol_options": { "connection_keepalive": {
                "interval": ROUTER_PING_INTERVAL,
                "timeout": ROUTER_PING_PATIENCE,
            } } },
        },
    });
    // The question goes over TLS, to a certificate that the router made for
    // itself at its start, so there is nothing to verify it by. Its health
    // is in clear text.
    cluster["transport_socket_matches"] = json!([
        {
            "name": "health",
            "match": { "health": true },
            "transport_socket": {
                "name": "envoy.transport_sockets.raw_buffer",
                "typed_config": { "@type": format!("{TYPE_URL}/envoy.extensions.transport_sockets.raw_buffer.v3.RawBuffer") },
            },
        },
        {
            "name": "questions",
            "match": {},
            "transport_socket": {
                "name": "envoy.transport_sockets.tls",
                "typed_config": {
                    "@type": format!("{TYPE_URL}/envoy.extensions.transport_sockets.tls.v3.UpstreamTlsContext"),
                    "common_tls_context": {},
                },
            },
        },
    ]);
    cluster["health_checks"] = json!([{
        "timeout": ROUTER_HEALTH_TIMEOUT,
        "interval": ROUTER_HEALTH_INTERVAL,
        "no_traffic_interval": ROUTER_HEALTH_INTERVAL,
        "unhealthy_threshold": 1,
        "healthy_threshold": 1,
        "grpc_health_check": { "service_name": ROUTER_HEALTH_SERVICE },
        "transport_socket_match_criteria": { "health": true },
    }]);
    cluster
}

#[cfg(test)]
mod tests {
    use super::*;

    const ISSUER: &str = "https://issuer.example";

    /// The door's files where no model was retired.
    fn config(models: &[PlacedModel], issuer: &str) -> Config {
        super::config(models, &[], &[], issuer)
    }

    /// The models of a platform file, as the record reads them.
    fn models(text: &str) -> Vec<PlacedModel> {
        let platform: Platform = serde_saphyr::from_str(&format!(
            "kind: Platform\nversion: v1alpha1\ncluster: lab\nrelease: 0.9.0\nmodels:\n{text}"
        ))
        .unwrap();
        platform.models
    }

    fn version(id: &str, weight: u32, phase: &str) -> String {
        format!(
            "      - {{ id: {id}, source: \"s3://acme/m\", gpu: {{ type: nvidia-l4, count: 1 }}, maxModelLen: 32768, router: blind, replicas: 1, weight: {weight}, phase: {phase} }}\n"
        )
    }

    fn model(name: &str, callers: &str, classes: &str, versions: &[String]) -> String {
        format!(
            "  - team: support\n    name: {name}\n    servedName: {name}\n    callers: [{callers}]\n    classes: [{classes}]\n    versions:\n{}",
            versions.concat()
        )
    }

    const CHAT: &str = "{ name: chat, slo: { ttft: 1s, tpot: 50ms, goodput: 99% } }";
    const BATCH: &str = "{ name: batch, sheddable: true }";

    fn serving() -> String {
        model(
            "assistant",
            "\"pod:apps/web\", growth/triage",
            &format!("{CHAT}, {BATCH}"),
            &[
                version("11111111", 20, "leaving"),
                version("22222222", 80, "serving"),
            ],
        )
    }

    fn file(config: &Config, name: &str) -> Value {
        serde_saphyr::from_str(
            config
                .routes
                .get(name)
                .or_else(|| config.files.get(name))
                .unwrap(),
        )
        .unwrap()
    }

    fn routes_of(config: &Config) -> Vec<Value> {
        file(config, ROUTES_FILE)["resources"][0]["virtual_hosts"][0]["routes"]
            .as_array()
            .unwrap()
            .clone()
    }

    fn cluster(config: &Config, name: &str) -> Value {
        file(config, CLUSTERS_FILE)["resources"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == name)
            .unwrap_or_else(|| panic!("no cluster {name}"))
            .clone()
    }

    /// The route that takes a path, by its match and its headers' rules.
    fn route(config: &Config, name: &str) -> Value {
        routes_of(config)
            .into_iter()
            .find(|r| r["name"] == name)
            .unwrap_or_else(|| panic!("no route {name}"))
    }

    fn principals(route: &Value) -> Vec<String> {
        route["typed_per_filter_config"][CALLERS_FILTER]["rbac"]["rules"]["policies"]["callers"]
            ["principals"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|p| {
                p["metadata"]["value"]["string_match"]["exact"]
                    .as_str()
                    .unwrap_or("anybody")
                    .to_owned()
            })
            .collect()
    }

    fn direct(config: &Config, prefix: &str) -> (String, String) {
        let route = routes_of(config)
            .into_iter()
            .find(|r| {
                r["match"]["path_separated_prefix"] == prefix && r["direct_response"].is_object()
            })
            .unwrap_or_else(|| panic!("no answer for {prefix}"));
        assert_eq!(route["direct_response"]["status"], 404);
        assert_eq!(principals(&route), ["anybody"]);
        (
            route["metadata"]["filter_metadata"][ROUTE_METADATA]["code"]
                .as_str()
                .unwrap()
                .to_owned(),
            route["direct_response"]["body"]["inline_string"]
                .as_str()
                .unwrap()
                .to_owned(),
        )
    }

    /// The proof of a version with classes of its own names those, and the
    /// callers name the ones that they are promised so far.
    #[test]
    fn a_version_that_is_tried_has_its_own_classes_at_its_own_address() {
        let one = version("11111111", 100, "serving");
        let two = version("22222222", 0, "proving").replace(
            "replicas: 1",
            "classes: [{ name: talk, sheddable: true }], replicas: 1",
        );
        let classes = "{ name: chat, sheddable: true }, { name: batch, sheddable: true }";
        let tried = model("assistant", "growth/triage", classes, &[one, two]);
        let config = config(&models(&tried), ISSUER);
        let of = |name: &str| {
            let route = route(&config, name);
            route["match"]["headers"][0]["string_match"]["safe_regex"]["regex"].clone()
        };
        assert_eq!(of("support/assistant named"), "chat|batch");
        assert_eq!(of("support/assistant@22222222 named"), "talk");
    }

    #[test]
    fn a_model_that_serves_splits_by_weight_among_its_versions() {
        let config = config(&models(&serving()), ISSUER);
        for class in ["named", "none", "unknown"] {
            let route = route(&config, &format!("support/assistant {class}"));
            let clusters: Vec<(&str, u64)> = route["route"]["weighted_clusters"]["clusters"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| (c["name"].as_str().unwrap(), c["weight"].as_u64().unwrap()))
                .collect();
            assert_eq!(
                clusters,
                [
                    ("support/assistant-11111111/pods", 20),
                    ("support/assistant-22222222/pods", 80)
                ]
            );
            assert_eq!(
                route["stat_prefix"],
                format!("support/assistant/{class}"),
                "a request is counted with its kind"
            );
        }
        let named = route(&config, "support/assistant named");
        assert_eq!(
            named["match"]["headers"][0]["string_match"]["safe_regex"]["regex"],
            "chat|batch"
        );
        let first = &named["route"]["weighted_clusters"]["clusters"][0]["typed_per_filter_config"];
        assert_eq!(
            first[OBJECTIVE_FILTER]["mutations"]["request_mutations"][0]["append"]["header"],
            json!({ "key": OBJECTIVE_HEADER, "value": "assistant-11111111-%REQ(tenir-class)%" })
        );
        assert_eq!(
            first[ROUTER_FILTER]["overrides"]["grpc_service"]["envoy_grpc"]["cluster_name"],
            "support/assistant-11111111/router"
        );
        let unknown = route(&config, "support/assistant unknown");
        assert!(
            unknown["route"]["weighted_clusters"]["clusters"][0]["typed_per_filter_config"]
                .get(OBJECTIVE_FILTER)
                .is_none()
        );
    }

    /// The token of a Tenir task or agent is not of the API server's issuer.
    /// The door verifies no other, so such a caller has no principal, and one
    /// that is alone leaves the model closed.
    #[test]
    fn only_the_pods_a_model_names_may_call_it() {
        let named = config(&models(&serving()), ISSUER);
        assert_eq!(
            principals(&route(&named, "support/assistant named")),
            ["system:serviceaccount:apps:web"]
        );
        assert_eq!(named.callers, ["apps"]);
        let tasks = config(
            &models(&model(
                "assistant",
                "growth/triage",
                CHAT,
                &[version("22222222", 100, "serving")],
            )),
            ISSUER,
        );
        let route = route(&tasks, "support/assistant named");
        assert!(principals(&route).is_empty());
        assert_eq!(
            route["typed_per_filter_config"][CALLERS_FILTER]["rbac"]["rules"],
            json!({ "action": "ALLOW", "policies": {} })
        );
        assert!(tasks.callers.is_empty());
    }

    /// The door's files where a task or an agent names a model.
    fn called_by_workloads(models: &[PlacedModel], former: &[FormerCaller]) -> Config {
        config_with(models, &[], former, ISSUER, Some("ate-system"))
    }

    fn regexes(route: &Value) -> Vec<String> {
        let rules = &route["typed_per_filter_config"][CALLERS_FILTER]["rbac"]["rules"];
        let principals = &rules["policies"]["callers"]["principals"];
        let of = |p: &Value| {
            p.pointer("/metadata/value/string_match/safe_regex/regex")
                .cloned()
        };
        let found = principals.as_array().into_iter().flatten().filter_map(of);
        found.map(|r| r.as_str().unwrap().to_owned()).collect()
    }

    /// The whole of `text`, as Envoy's matcher takes an expression.
    fn whole(regex: &str, text: &str) -> bool {
        regex::Regex::new(&format!("^(?:{regex})$"))
            .unwrap()
            .is_match(text)
    }

    #[test]
    fn the_task_a_model_names_calls_it_and_no_other_actor_does() {
        let config = called_by_workloads(&models(&serving()), &[]);
        let route = route(&config, "support/assistant named");
        let [triage] = regexes(&route).try_into().unwrap();
        // The rule reads the claims of Agent Substrate's tokens alone.
        let rules = &route["typed_per_filter_config"][CALLERS_FILTER]["rbac"]["rules"];
        let principals = &rules["policies"]["callers"]["principals"];
        assert_eq!(principals.as_array().unwrap().len(), 2);
        let paths = |i: usize| principals[i]["metadata"]["path"].clone();
        assert_eq!(paths(0), json!([{ "key": CLAIMS }, { "key": "sub" }]));
        assert_eq!(
            paths(1),
            json!([{ "key": WORKLOAD_CLAIMS }, { "key": "sub" }])
        );

        const RUN: &str = "20261120t070003-7f3a";
        const HASH: &str = "4be1a3c5d7e90f1a2b3c";
        for suffix in [
            RUN.to_owned(),
            format!("s1f2e3d-{RUN}"),
            HASH.to_owned(),
            format!("p{HASH}"),
        ] {
            let subject = format!("actor/growth/triage--{suffix}");
            assert!(whole(&triage, &subject), "{subject}");
        }
        for subject in [
            format!("actor/growth/triage--t214-{RUN}"),
            format!("actor/growth/triage-two--{RUN}"),
            format!("actor/growth/triage--x--{RUN}"),
            format!("actor/growth/my-triage--{RUN}"),
            format!("actor/support/triage--{RUN}"),
            format!("actor/tenir-trial/triage--{RUN}"),
            format!("actor/growth/triage--{RUN}/x"),
            format!("actor/growth/triage-{RUN}"),
            "actor/growth/triage".to_owned(),
            "actor/growth/triage--".to_owned(),
            "system:serviceaccount:growth:triage".to_owned(),
        ] {
            assert!(!whole(&triage, &subject), "{subject}");
        }
    }

    /// Through a whole move to a newer version, a task takes the routes of the
    /// pods, with their weights. The version that is tried is reached by its
    /// proof alone, and a task that was dropped meanwhile reads the same in
    /// each state.
    #[test]
    fn a_task_moves_to_a_newer_version_as_the_pods_do() {
        let former: Vec<FormerCaller> = serde_saphyr::from_str(
            "- { team: support, name: assistant, caller: growth/nightly, dropped: 2026-12-20 }",
        )
        .unwrap();
        let state = |older: (u32, &str), newer: (u32, &str)| {
            let versions = [
                version("11111111", older.0, older.1),
                version("22222222", newer.0, newer.1),
            ];
            let callers = "\"pod:apps/web\", growth/triage";
            let text = model("assistant", callers, CHAT, &versions);
            called_by_workloads(&models(&text), &former)
        };
        let nightly = principal(
            &Caller::Workload(WorkloadRef::parse("growth/nightly").unwrap()),
            true,
        );
        for (older, newer) in [
            ((100, "serving"), (0, "proving")),
            ((80, "serving"), (20, "serving")),
            ((0, "leaving"), (100, "serving")),
        ] {
            let config = state(older, newer);
            let sent: Vec<_> = [("11111111", older.0), ("22222222", newer.0)]
                .into_iter()
                .filter(|(_, weight)| *weight > 0)
                .map(|(id, weight)| (format!("support/assistant-{id}/pods"), json!(weight)))
                .collect();
            for class in ["named", "none", "unknown"] {
                let route = route(&config, &format!("support/assistant {class}"));
                // One route for both kinds of caller, so one set of weights.
                assert_eq!(principals(&route).len(), 2, "{newer:?}");
                assert_eq!(regexes(&route).len(), 1, "{newer:?}");
                let clusters = route["route"]["weighted_clusters"]["clusters"].as_array();
                let clusters: Vec<_> = clusters
                    .unwrap()
                    .iter()
                    .map(|c| (c["name"].as_str().unwrap().to_owned(), c["weight"].clone()))
                    .collect();
                assert_eq!(clusters, sent, "{newer:?}");
            }
            let mut tried = 0;
            for route in routes_of(&config) {
                let about = &route["metadata"]["filter_metadata"][ROUTE_METADATA];
                let of = about["model"].as_str().unwrap_or_default();
                if !of.starts_with("support/assistant") {
                    continue;
                }
                let callers = &route["typed_per_filter_config"][CALLERS_FILTER];
                let callers = &callers["rbac"]["rules"]["policies"]["callers"]["principals"];
                let refused = about["refused"].as_str().unwrap();
                if route.get("direct_response").is_some() {
                    assert_eq!(
                        *callers,
                        json!([{ "not_id": { "or_ids": { "ids": [nightly] } } }])
                    );
                    assert!(refused.starts_with("Ask the team support to add you"));
                } else if of.contains('@') {
                    tried += 1;
                    let proof = account(
                        &models_namespace(&Name::new("support").unwrap()),
                        PROOF_ACCOUNT,
                    );
                    assert_eq!(*callers, json!([proof]));
                } else {
                    assert!(!callers.to_string().contains("nightly"), "{callers:#}");
                    assert!(refused.starts_with("Ask the team support to add you"));
                }
            }
            assert_eq!(tried > 0, newer.1 == "proving", "{newer:?}");
        }
    }

    /// The expression and the reading of the names that Tenir gives cannot
    /// part.
    #[test]
    fn the_suffixes_that_call_a_model_are_those_tenir_gives() {
        use tenir_record::actor::{CALLS_MODELS, Made, made};
        const RUN: &str = "20261120t070003-7f3a";
        const HASH: &str = "4be1a3c5d7e90f1a2b3c";
        for suffix in [
            RUN.to_owned(),
            format!("s1f2e3d-{RUN}"),
            format!("t214-{RUN}"),
            HASH.to_owned(),
            format!("p{HASH}"),
            format!("s1f2e3-{RUN}"),
            format!("{HASH}a"),
            "x".to_owned(),
        ] {
            let calls = !matches!(made(&suffix), None | Some(Made::TrialRun));
            assert_eq!(whole(CALLS_MODELS, &suffix), calls, "{suffix}");
        }
    }

    /// A subject is told as a team writes the caller, and one that is of no
    /// task or agent stays as it is.
    #[test]
    fn a_refusal_names_the_task_as_a_team_writes_it() {
        let filter = name_filter();
        let rule = &filter["typed_config"]["request_rules"][0];
        assert_eq!(rule["remove"], true);
        let rewrite = &rule["on_header_present"]["regex_value_rewrite"];
        let regex = regex::Regex::new(rewrite["pattern"]["regex"].as_str().unwrap()).unwrap();
        assert_eq!(rewrite["substitution"], "\\1/\\2");
        let named = |subject: &str| regex.replace(subject, "$1/$2").into_owned();
        assert_eq!(
            named("actor/growth/triage--20261120t070003-7f3a"),
            "growth/triage"
        );
        assert_eq!(
            named("actor/growth/a--b--4be1a3c5d7e90f1a2b3c"),
            "growth/a--b"
        );
        for other in [
            "actor/growth/triage",
            "actor/growth/triage--x",
            "system:serviceaccount:a:b",
        ] {
            assert_eq!(named(other), other);
        }
        assert!(
            STEERING_PREFIXES
                .iter()
                .any(|p| SUBJECT_HEADER.starts_with(p))
        );
    }

    /// Nothing of Agent Substrate is in the door of a cluster where no task
    /// or agent names a model, whomever its models list.
    #[test]
    fn without_a_task_that_names_a_model_nothing_of_agent_substrate_is_there() {
        let models = models(&serving());
        let off = config(&models, ISSUER);
        assert!(!off.workloads);
        assert_eq!(off.gateway, None);
        for text in off.files.values().chain(off.routes.values()) {
            for word in ["idp.", "workloads", "actor", "agent"] {
                assert!(!text.contains(word), "{word}");
            }
        }
        let on = called_by_workloads(&models, &[]);
        assert!(on.workloads);
        assert_eq!(on.gateway.as_deref(), Some("ate-system"));
        assert_ne!(on.digest, off.digest);
        assert_eq!(on.callers, off.callers);

        // Nor may the gateway come in while no model has or had such a caller.
        let pods = self::models(&model(
            "notes",
            "\"pod:apps/web\"",
            CHAT,
            &[version("22222222", 100, "serving")],
        ));
        assert_eq!(called_by_workloads(&pods, &[]).gateway, None);
        let former: Vec<FormerCaller> = serde_saphyr::from_str(
            "- { team: support, name: notes, caller: growth/triage, dropped: 2026-12-18 }",
        )
        .unwrap();
        let dropped = called_by_workloads(&pods, &former);
        assert_eq!(dropped.gateway.as_deref(), Some("ate-system"));
        let route = route(&dropped, "support/notes named");
        assert!(regexes(&route).is_empty());
    }

    #[test]
    fn a_platform_s_tasks_and_agents_say_whether_one_names_a_model() {
        let platform = |entries: &str| -> Platform {
            serde_saphyr::from_str(&format!(
                "kind: Platform\nversion: v1alpha1\ncluster: lab\nrelease: 0.9.0\n{entries}"
            ))
            .unwrap()
        };
        const IMAGE: &str = "ghcr.io/acme/a@sha256:4444444444444444444444444444444444444444444444444444444444444444";
        let task = |reach: &str, next: &str| {
            format!(
                "workloads:\n  - {{ workload: growth/triage, image: \"{IMAGE}\", original: \"{IMAGE}\", command: [/a], finishWithin: 5m, allocation: {{ cpu: 1, memory: 1Gi, atOnce: 1 }}, reach: {{ {reach} }}{next} }}\n"
            )
        };
        assert!(!workloads_call(&platform("")));
        assert!(!workloads_call(&platform(&task(
            "agents: [growth/notes]",
            ""
        ))));
        assert!(workloads_call(&platform(&task(
            "models: [support/assistant]",
            ""
        ))));
        let next = format!(
            ", next: {{ workload: growth/triage, image: \"{IMAGE}\", original: \"{IMAGE}\", command: [/a], finishWithin: 5m, allocation: {{ cpu: 1, memory: 1Gi, atOnce: 1 }}, reach: {{ models: [support/assistant] }} }}"
        );
        assert!(workloads_call(&platform(&task("", &next))));
        let agent = |reach: &str| {
            format!(
                "agents:\n  - {{ workload: growth/notes, image: \"{IMAGE}\", serve: {{ callers: [\"pod:apps/web\"] }}, allocation: {{ cpu: 1, memory: 1Gi, atOnce: 1 }}, reach: {{ {reach} }} }}\n"
            )
        };
        assert!(!workloads_call(&platform(&agent(
            "hosts: [api.github.com]"
        ))));
        assert!(workloads_call(&platform(&agent(
            "models: [support/assistant]"
        ))));
        let mut later = platform(&agent("hosts: [api.github.com]"));
        let named = platform(&agent("models: [support/assistant]"));
        later.agents[0].next = Some(Box::new(named.agents[0].clone()));
        assert!(workloads_call(&later));
    }

    #[test]
    fn a_version_being_proven_has_the_proof_s_path_alone() {
        let config = config(
            &models(&model(
                "assistant",
                "\"pod:apps/web\"",
                CHAT,
                &[
                    version("11111111", 100, "serving"),
                    version("22222222", 0, "proving"),
                ],
            )),
            ISSUER,
        );
        let proof = route(&config, "support/assistant@22222222 named");
        assert_eq!(
            principals(&proof),
            ["system:serviceaccount:tenir-models-support:tenir-proof"]
        );
        for route in routes_of(&config) {
            let reaches = route["route"]["weighted_clusters"]
                .to_string()
                .contains("22222222");
            let of_proof = route["name"]
                .as_str()
                .is_some_and(|n| n.starts_with("support/assistant@22222222 "));
            assert_eq!(reaches, of_proof, "{route:#}");
        }
        assert_eq!(config.callers, ["apps", "tenir-models-support"]);
        // Its pods and router are known before it takes a request.
        cluster(&config, "support/assistant-22222222/pods");
        cluster(&config, "support/assistant-22222222/router");
    }

    #[test]
    fn a_model_without_a_version_to_call_says_why() {
        let proving = config(
            &models(&model(
                "assistant",
                "\"pod:apps/web\"",
                CHAT,
                &[version("22222222", 0, "proving")],
            )),
            ISSUER,
        );
        let (code, sentence) = direct(&proving, "/support/assistant");
        assert_eq!(code, "model_being_proven");
        assert!(sentence.contains("still being proven"), "{sentence}");
        let leaving = config(
            &models(&model(
                "assistant",
                "\"pod:apps/web\"",
                CHAT,
                &[version("11111111", 0, "leaving")],
            )),
            ISSUER,
        );
        let (code, sentence) = direct(&leaving, "/support/assistant");
        assert_eq!(code, "model_retired");
        assert!(sentence.contains("was retired"), "{sentence}");
        // It takes nothing new, and ends what it began.
        cluster(&leaving, "support/assistant-11111111/pods");
        let last = routes_of(&leaving).pop().unwrap();
        assert_eq!(last["match"], json!({ "prefix": "/" }));
        assert!(
            last["direct_response"]["body"]["inline_string"]
                .as_str()
                .unwrap()
                .contains("knows no model"),
        );
    }

    /// Whoever could call a model still reaches the door once it is retired,
    /// and reads there when that was. Nobody reaches a model by it.
    #[test]
    fn a_model_that_was_retired_says_since_when() {
        let retired: Vec<RetiredModel> = serde_saphyr::from_str(
            "- { team: support, name: drafts, callers: [growth/triage, \"pod:drafts-apps/writer\", \"pod:apps/web\"], retired: 2026-12-20 }",
        )
        .unwrap();
        let before = config(&models(&serving()), ISSUER);
        let after = super::config(&models(&serving()), &retired, &[], ISSUER);
        assert_eq!(before.callers, ["apps"]);
        assert_eq!(after.callers, ["apps", "drafts-apps"]);
        // One route more, and nothing else but the version.
        assert_ne!(after.routes_version, before.routes_version);
        assert_eq!(after.files, before.files);
        let count = |c: &Config| {
            file(c, CLUSTERS_FILE)["resources"]
                .as_array()
                .unwrap()
                .len()
        };
        assert_eq!(count(&after), count(&before));
        let mut routes = routes_of(&after);
        let of_models = |routes: Vec<Value>| -> Vec<Value> {
            let status = |r: &Value| r["match"].to_string().contains(door::STATUS_HEADER);
            routes.into_iter().filter(|r| !status(r)).collect()
        };
        let at = routes.len() - 2;
        let gone = routes.remove(at);
        assert_eq!(of_models(routes), of_models(routes_of(&before)));
        assert_eq!(gone["direct_response"]["status"], 404);
        assert_eq!(
            gone["direct_response"]["body"]["inline_string"],
            "The model support/drafts was retired on 2026-12-20: ask the team support which model takes its place."
        );
        assert_eq!(
            gone["metadata"]["filter_metadata"][ROUTE_METADATA]["code"],
            "model_retired"
        );
        // The model's address, and that of each of its versions.
        assert_eq!(
            gone["match"],
            json!({ "safe_regex": { "regex": "/support/drafts(@[^/]*)?(/.*)?" } })
        );

        // The last model is gone too: its callers alone reach the door.
        let last = super::config(&[], &retired, &[], ISSUER);
        assert_eq!(last.callers, ["apps", "drafts-apps"]);
    }

    /// A caller that a model dropped still reaches the door, and reads there
    /// whom to ask and nothing of how the model does: no route lets it in.
    #[test]
    fn a_caller_that_was_dropped_reads_that_it_was() {
        let former: Vec<FormerCaller> = serde_saphyr::from_str(
            "- { team: support, name: assistant, caller: \"pod:batch-apps/nightly\", dropped: 2026-12-20 }",
        )
        .unwrap();
        let dropped = "system:serviceaccount:batch-apps:nightly";
        let proving = model(
            "assistant",
            "\"pod:apps/web\"",
            CHAT,
            &[version("11111111", 0, "proving")],
        );
        for text in [serving(), proving] {
            let before = config(&models(&text), ISSUER);
            let after = super::config(&models(&text), &[], &former, ISSUER);
            let mut callers = before.callers.clone();
            callers.push("batch-apps".to_owned());
            callers.sort();
            assert_eq!(after.callers, callers);
            assert_eq!(after.files, before.files);
            let (was, now) = (routes_of(&before), routes_of(&after));
            assert_eq!(was.len(), now.len());
            let of_it = |route: &Value| {
                let of = &route["metadata"]["filter_metadata"][ROUTE_METADATA]["model"];
                of.as_str()
                    .is_some_and(|m| m.starts_with("support/assistant"))
            };
            let routes: Vec<_> = now.iter().filter(|route| of_it(route)).collect();
            assert!(!routes.is_empty());
            for route in routes {
                let filter = &route["typed_per_filter_config"][CALLERS_FILTER];
                let principals = &filter["rbac"]["rules"]["policies"]["callers"]["principals"];
                if route.get("direct_response").is_none() {
                    assert!(!principals.to_string().contains(dropped), "{route:#}");
                    continue;
                }
                let [only] = principals.as_array().unwrap().as_slice() else {
                    panic!("{principals:#}")
                };
                let not = &only["not_id"]["or_ids"]["ids"];
                assert_eq!(not, &json!([account("batch-apps", "nightly")]));
                let refused = &route["metadata"]["filter_metadata"][ROUTE_METADATA]["refused"];
                assert!(
                    refused
                        .as_str()
                        .unwrap()
                        .starts_with("Ask the team support to add you"),
                    "{refused}"
                );
            }
        }
    }

    /// Each of these was missing once, on a cluster, and what then went wrong
    /// is what CI's job `door` shows by taking it out again.
    #[test]
    fn the_settings_that_keep_a_request_from_hanging_or_straying_are_there() {
        let config = config(&models(&serving()), ISSUER);
        let bootstrap = file(&config, "bootstrap.yaml");
        let filters = &bootstrap["static_resources"]["listeners"][0]["filter_chains"][0]["filters"]
            [0]["typed_config"]["http_filters"];
        let ask = filters
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["name"] == ROUTER_FILTER)
            .unwrap();
        assert_eq!(ask["disabled"], true);
        // Made for a request that came this far, and for no reply to another.
        let made = &ask["typed_config"]["xds_matcher"]["matcher_tree"];
        assert_eq!(made["input"]["typed_config"]["header_name"], ":path");
        let ask = &made["prefix_match_map"]["map"]["/"]["action"]["typed_config"]["typed_config"]["typed_config"];
        assert_eq!(
            ask["metadata_options"],
            json!({ "receiving_namespaces": { "untyped": ["envoy.lb"] } })
        );
        assert_eq!(ask["failure_mode_allow"], true);
        assert_eq!(ask["route_cache_action"], "RETAIN");
        // What the router is shown is a list, so a header that a later router
        // acts on is not a caller's to send.
        let shown = ask["forward_rules"]["allowed_headers"]["patterns"]
            .as_array()
            .unwrap();
        assert_eq!(shown.len(), ROUTER_HEADERS.len());
        assert!(shown.contains(&json!({ "exact": OBJECTIVE_HEADER })));
        assert_eq!(
            file(&config, ROUTES_FILE)["resources"][0]["virtual_hosts"][0]["request_body_buffer_limit"],
            KEPT_BODY_BYTES
        );
        // Shorter than the five seconds after which the model's server closes
        // a connection that carries nothing.
        assert_eq!(
            cluster(&config, "support/assistant-22222222/pods")["typed_extension_protocol_options"]
                ["envoy.extensions.upstreams.http.v3.HttpProtocolOptions"]["common_http_protocol_options"]
                ["idle_timeout"],
            "4s"
        );
        let router = cluster(&config, "support/assistant-22222222/router");
        assert_eq!(
            router["load_assignment"]["endpoints"][0]["lb_endpoints"][0]["endpoint"],
            json!({
                "address": { "socket_address": { "address": "assistant-22222222-router.tenir-models-support.svc", "port_value": 9002 } },
                "health_check_config": { "port_value": 9003 },
            })
        );
        let health = &router["health_checks"][0];
        assert_eq!(health["interval"], "1s");
        assert_eq!(health["no_traffic_interval"], "1s");
        assert_eq!(health["unhealthy_threshold"], 1);
        assert_eq!(health["grpc_health_check"]["service_name"], "readiness");
        assert_eq!(
            router["common_lb_config"]["healthy_panic_threshold"]["value"].as_f64(),
            Some(0.0)
        );
        assert_eq!(
            router["typed_extension_protocol_options"]["envoy.extensions.upstreams.http.v3.HttpProtocolOptions"]
                ["explicit_http_config"]["http2_protocol_options"]["connection_keepalive"],
            json!({ "interval": "240s", "timeout": "2s" })
        );
        // The router's server closes a silent connection at the fourth ping,
        // which has to come after the door itself has given up.
        let seconds = |text: &str| -> u32 { text.strip_suffix('s').unwrap().parse().unwrap() };
        assert!(3 * seconds(ROUTER_PING_INTERVAL) > seconds(IDLE_ANSWER));
        assert!(seconds(ROUTER_IDLE_CONNECTION) < seconds(ROUTER_PING_INTERVAL));
        assert_eq!(
            router["outlier_detection"]["consecutive_local_origin_failure"],
            1
        );
        for class in ["named", "none", "unknown", "models"] {
            let retry =
                &route(&config, &format!("support/assistant {class}"))["route"]["retry_policy"];
            assert_eq!(
                retry["retry_on"],
                "connect-failure,refused-stream,reset-before-request"
            );
            assert_eq!(
                retry["retry_host_predicate"][0]["name"],
                "envoy.retry_host_predicates.previous_hosts"
            );
        }
    }

    #[test]
    fn the_version_follows_every_change_and_no_order() {
        let (one, two) = (
            serving(),
            model(
                "triage",
                "\"pod:apps/web\"",
                CHAT,
                &[version("33333333", 100, "serving")],
            ),
        );
        let there = config(&models(&format!("{one}{two}")), ISSUER);
        let back = config(&models(&format!("{two}{one}")), ISSUER);
        assert_eq!(there, back);
        for changed in [
            one.replace("weight: 20", "weight: 30")
                .replace("weight: 80", "weight: 70"),
            one.replace("pod:apps/web", "pod:apps/other"),
            one.replace("name: batch", "name: nightly"),
        ] {
            let changed = config(&models(&format!("{changed}{two}")), ISSUER);
            assert_ne!(changed.routes_version, there.routes_version);
            assert_eq!(changed.digest, there.digest, "the pods do not roll");
        }
        for name in [ROUTES_FILE, CLUSTERS_FILE] {
            assert_eq!(
                file(&there, name)["version_info"],
                there.routes_version.as_str()
            );
        }
        let elsewhere = config(&models(&format!("{one}{two}")), "https://other.example");
        assert_eq!(elsewhere.routes_version, there.routes_version);
        assert_ne!(elsewhere.digest, there.digest, "the pods roll");
    }

    /// A ConfigMap holds a mebibyte. Models of the longest names, with ten
    /// classes and a version taking over, fit by the dozen.
    #[test]
    fn many_models_fit_one_config_map() {
        let classes: Vec<String> = (0..tenir_record::traffic::SLO_CLASSES_MAX)
            .map(|i| {
                let name = format!(
                    "{}{i}",
                    "c".repeat(tenir_record::traffic::CLASS_NAME_MAX - 1)
                );
                format!("{{ name: {name}, slo: {{ ttft: 1s, tpot: 50ms, goodput: 99% }} }}")
            })
            .collect();
        let text: String = (10..50)
            .map(|i| {
                model(
                    &format!("{}{i}", "m".repeat(tenir_record::model::NAME_MAX - 2)),
                    "\"pod:apps/web\"",
                    &classes.join(", "),
                    &[
                        version("11111111", 20, "leaving"),
                        version("22222222", 80, "serving"),
                    ],
                )
            })
            .collect();
        let config = config(&models(&text), ISSUER);
        let size: usize = config.routes.values().map(String::len).sum();
        assert!(size < 1024 * 1024, "40 models take {size} bytes");
    }
}
