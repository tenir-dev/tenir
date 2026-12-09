// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The door's Envoy configuration, from the record's accepted agents.
//!
//! The door is Agent Substrate's pinned Envoy, in `tenir-door`, configured
//! from files alone: a bootstrap, listeners, clusters, routes and two secrets,
//! laid out as a ConfigMap that the pod mounts at `/etc/door`. Listeners,
//! clusters and routes are file-based resources with a watched directory, so
//! that a new agent reloads them without a restart, and a stream open across
//! the reload keeps flowing (cluster check C2). The files are what check C2
//! ran on a cluster, with the stub that played the session driver replaced by
//! each team's driver, and the fixes of the review of 2026-12-08.
//!
//! What a request meets, in order (design 6 and 19.5):
//!
//! 1. Whatever a caller sent in `ate-target-actor`, in [`ROUTE_HEADER`] and
//!    in any `x-envoy-*` header is dropped.
//! 2. The route marks the request with [`ROUTE_HEADER`]: which agent, and
//!    whether it is the serving route or the candidate route.
//! 3. The token is checked against two issuers. Each issuer's claims go to
//!    the driver under a key of its own, [`POD_CLAIMS`] and [`ACTOR_CLAIMS`].
//! 4. The team's external authorisation filter, turned on by that team's
//!    routes alone, asks the team's session driver who the caller is and
//!    which actor serves it.
//! 5. The answer's `ate-target-actor` must name an actor of the route's own
//!    team, or the request is refused (403).
//! 6. The router, over mTLS with the door's pod certificate, resumes the
//!    actor. A path under `/_tenir/` is never passed on, whatever the driver
//!    answered: the driver answers those calls itself.
//!
//! The driver of the route's team sees every finished request through the
//! gRPC access log. A team's session driver serves the Service
//! `session-driver` in `tenir-runs-<team>` on one port, [`DRIVER_PORT`], gRPC
//! over TLS with a certificate of the `servicedns` signer. The API server's
//! signing keys, which Envoy cannot fetch itself because it sends no token of
//! its own, come from the key relay beside Envoy in the door's own pod
//! ([`KEY_RELAY`]), never from a team's driver (design 19.4).

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use tenir_record::agent::{ANSWER_LIMIT_SECONDS, Caller};
use tenir_record::charter::WorkloadType;
use tenir_record::platform::{Parameter, Platform};
use tenir_record::workload::Completeness;
use tenir_record::{Name, Snapshot};

use crate::Index;

/// The door's namespace, and the Service callers use.
pub const NAMESPACE: &str = "tenir-door";
pub const SERVICE: &str = "agents";
/// The door's address, as a caller's egress rule and a certificate name it.
pub const HOST: &str = "agents.tenir-door.svc";
/// The audience of every token the door accepts.
pub const AUDIENCE: &str = "https://agents.tenir-door.svc";
/// The door's service account, whose pod certificate is its identity towards
/// the router: `spiffe://cluster.local/ns/tenir-door/sa/door`.
pub const ACCOUNT: &str = "door";
/// A team's session driver: the Service in the team's runs namespace.
pub const DRIVER_SERVICE: &str = "session-driver";
/// The one port of a driver (design 19.6): gRPC over TLS, for Envoy's
/// external authorisation and its access log service, and nothing else.
pub const DRIVER_PORT: u16 = 9001;
/// The API server's issuer, unless the pack's parameter says another.
pub const DEFAULT_ISSUER: &str = "https://kubernetes.default.svc.cluster.local";

/// The namespace of Envoy's dynamic metadata that holds a verified token's
/// claims, which the external authorisation sends the driver as its
/// metadata context.
pub const CLAIMS_NAMESPACE: &str = "envoy.filters.http.jwt_authn";
/// The key, in [`CLAIMS_NAMESPACE`], of the claims of a token that the API
/// server signed: the caller is a pod, `system:serviceaccount:<ns>:<account>`.
/// Present only when that issuer's key verified the token.
pub const POD_CLAIMS: &str = "pod_claims";
/// The key, in [`CLAIMS_NAMESPACE`], of the claims of a token that Agent
/// Substrate's issuer signed: the caller is an actor,
/// `actor/<atespace>/<actor>`. Present only when that issuer's key verified
/// the token.
pub const ACTOR_CLAIMS: &str = "actor_claims";

/// The header that names the actor a request goes to. Only a driver's answer
/// sets it, and only to an actor of the route's team.
pub const TARGET_HEADER: &str = "ate-target-actor";
/// The header the door sets, from the route alone, on every request to an
/// agent: `<team>/<agent>` on the serving route, `<team>/<agent>/_candidate`
/// on the candidate route. A caller's own value is dropped first. On the
/// candidate route the version is the path's segment after
/// `/<team>/<agent>/_candidate/`, which the route holds to the shape of a
/// name. The driver reads both from the check, and the access log carries the
/// header.
pub const ROUTE_HEADER: &str = "tenir-door-route";
/// The path segment of the candidate route, `/<team>/<agent>/_candidate/<version>/`
/// (design 6.7, 19.10).
pub const CANDIDATE: &str = "_candidate";
/// Paths under `/<team>/<agent>/_tenir` (and under a candidate's) are the
/// driver's own calls, never passed on to the agent (design 19.5).
pub const RESERVED: &str = "_tenir";

/// The key relay: Tenir's image beside Envoy, in the door's own pod. It reads
/// the API server's signing keys with the pod's own service account token,
/// and serves them on the pod's loopback address, `GET /k8s/jwks`. The
/// door's Deployment runs `tenir` with these arguments, then `--issuer` and
/// the API server's issuer ([`key_relay_args`]).
pub const KEY_RELAY: &[&str] = &[
    "key-relay",
    "--listen",
    "127.0.0.1:9002",
    "--jwks-url",
    "https://kubernetes.default.svc/openid/v1/jwks",
];
/// Where the key relay serves the API server's keys, as Envoy fetches them.
pub const KEY_RELAY_PORT: u16 = 9002;
pub const KEY_RELAY_PATH: &str = "/k8s/jwks";

/// The door's readiness listener, on the pod's address and plain HTTP, which
/// the kubelet's probes call. No Service names it and the network policy
/// admits no pod to it.
pub const READY_PORT: u16 = 8081;
/// Answers 200 while the key relay serves the API server's keys.
pub const READY_POD_KEYS: &str = "/ready/pod-keys";
/// Answers 200 while Agent Substrate's issuer serves its keys.
pub const READY_ACTOR_KEYS: &str = "/ready/actor-keys";

/// How long a lifetime an actor token asks for, in seconds. Egress mints it
/// for 5 to 60 minutes and caches it.
const ACTOR_TOKEN_SECONDS: u32 = 900;

/// The shape of a name ([`Name`]) and of an actor's name, as a regular
/// expression, without its length: a bounded repetition such as `{0,61}`
/// makes RE2's program larger than Envoy allows (cluster check of the job
/// `door`), and the driver, which knows the versions, and the router, which
/// knows the actors, refuse a name that is too long.
const NAME_PATTERN: &str = "[a-z0-9]([a-z0-9-]*[a-z0-9])?";
/// The largest RE2 program Envoy accepts in the door's regular expressions.
/// Envoy's default, 100, refuses a route of an agent whose team's and
/// agent's names are long; the longest names, 63 and 40 characters, make
/// patterns of about 160 characters.
const REGEX_PROGRAM_SIZE: u32 = 1000;

/// The filters of the listener, by the names the routes use.
const STRIP_FILTER: &str = "strip_caller_headers";
const MARK_FILTER: &str = "mark_route";
const TEAM_FILTER: &str = "hold_to_team";

/// Where the pod mounts what the configuration reads.
const CONFIG_DIR: &str = "/etc/door";
const SERVING_DIR: &str = "/run/door/serving";
const CLIENT_DIR: &str = "/run/door/client";
const TRUST_BUNDLE: &str = "/run/door/servicedns-ca/trust-bundle.pem";

const TYPE_URL: &str = "type.googleapis.com";

/// The arguments of the key relay's container, for the API server's
/// `issuer`: the relay serves no key while the API server's discovery
/// document names another issuer.
pub fn key_relay_args(issuer: &str) -> Vec<String> {
    KEY_RELAY
        .iter()
        .map(|a| (*a).to_owned())
        .chain(["--issuer".to_owned(), issuer.to_owned()])
        .collect()
}

/// An accepted agent, as far as the door cares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agent {
    pub team: Name,
    pub name: Name,
    /// How long one answer may take, which the route's timeout is.
    pub answer_seconds: u64,
    pub callers: Vec<Caller>,
}

/// The accepted agents of the record, by team and name: workloads of the
/// type agent that are more than declared.
pub fn agents(record: &Snapshot) -> Vec<Agent> {
    let mut agents: Vec<Agent> = record
        .workloads
        .iter()
        .filter(|(_, dir)| {
            dir.workload.workload_type == WorkloadType::Agent
                && dir.workload.completeness(dir.scenarios.len()) != Completeness::Declared
        })
        .map(|(workload, dir)| {
            let serve = dir.workload.serve.as_ref();
            Agent {
                team: workload.team.clone(),
                name: workload.name.clone(),
                answer_seconds: serve
                    .and_then(|s| s.answer_within.as_ref())
                    .map_or(ANSWER_LIMIT_SECONDS, |d| {
                        d.seconds().min(ANSWER_LIMIT_SECONDS)
                    }),
                callers: serve.map(|s| s.callers.clone()).unwrap_or_default(),
            }
        })
        .collect();
    agents.sort_by(|a, b| (&a.team, &a.name).cmp(&(&b.team, &b.name)));
    agents
}

/// The door's files for the record's accepted agents, on this platform. The
/// namespace of Agent Substrate, where the router and the issuer of actor
/// tokens are, and the issuer of the API server's tokens come from the
/// platform's components, and from the packs' defaults where a component
/// names none. Without a door component the config is empty, and no
/// template reads it.
pub(super) fn config_of(record: &Snapshot, platform: &Platform, packs: &Index) -> Config {
    let parameter = |pack: &str, name: &str| -> Option<String> {
        let component = platform
            .components
            .iter()
            .find(|c| c.pack.as_str() == pack)?;
        match component.parameters.get(name) {
            Some(Parameter::Text(text)) => Some(text.clone()),
            _ => packs
                .get(pack)?
                .parameters
                .iter()
                .find(|p| p.name == name)?
                .default
                .clone(),
        }
    };
    if !platform
        .components
        .iter()
        .any(|c| c.pack.as_str() == "door")
    {
        return Config::default();
    }
    let substrate =
        parameter("agent-substrate", "namespace").unwrap_or_else(|| "ate-system".into());
    let issuer = parameter("door", "serviceAccountIssuer").unwrap_or_else(|| DEFAULT_ISSUER.into());
    config(&agents(record), &substrate, &issuer)
}

/// What the door's pack renders its objects from.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Config {
    /// The files of the ConfigMap the pod mounts at `/etc/door`, by name.
    pub files: BTreeMap<String, String>,
    /// The namespaces whose pods may reach the door: the teams' runs
    /// namespaces, the namespace of Agent Substrate's egress gateway, where
    /// every task's and agent's call comes from, and the namespaces of the
    /// pods that agents name as callers.
    pub callers: Vec<String>,
    /// The arguments of the key relay's container ([`key_relay_args`]).
    pub relay: Vec<String>,
}

/// The door's files for these agents. `substrate` is the namespace of Agent
/// Substrate, where the router and the issuer of actor tokens are, and
/// `issuer` the API server's issuer of service account tokens.
pub fn config(agents: &[Agent], substrate: &str, issuer: &str) -> Config {
    let teams: BTreeSet<&Name> = agents.iter().map(|a| &a.team).collect();
    let mut files = BTreeMap::new();
    files.insert("bootstrap.yaml".to_owned(), yaml(&bootstrap()));
    files.insert(
        "lds.yaml".to_owned(),
        yaml(&listeners(&teams, issuer, substrate)),
    );
    files.insert("cds.yaml".to_owned(), yaml(&clusters(&teams, substrate)));
    files.insert("rds.yaml".to_owned(), yaml(&routes(agents)));
    files.insert(
        "sds-serving.yaml".to_owned(),
        yaml(&secret("serving", SERVING_DIR)),
    );
    files.insert(
        "sds-client.yaml".to_owned(),
        yaml(&secret("client", CLIENT_DIR)),
    );
    let mut callers: BTreeSet<String> = BTreeSet::new();
    if !agents.is_empty() {
        callers.insert(substrate.to_owned());
    }
    callers.extend(teams.iter().map(|team| format!("tenir-runs-{team}")));
    for agent in agents {
        for caller in &agent.callers {
            if let Caller::Pod { namespace, .. } = caller {
                callers.insert(namespace.to_string());
            }
        }
    }
    Config {
        files,
        callers: callers.into_iter().collect(),
        relay: key_relay_args(issuer),
    }
}

/// The rule that a caller's egress policy holds for the door, in Agent
/// Substrate's own form: the egress gateway puts a token for the calling
/// actor in place of the placeholder in `Authorization`. It names the door's
/// short name and its full name, because the actor's name resolution asks
/// for both and the actor calls the short one (cluster check C3).
pub fn egress_rule() -> Value {
    json!({
        "https": {
            "hostnames": [HOST, format!("{HOST}.cluster.local")],
            "effects": {
                "replaceHeaders": [{
                    "header": "Authorization",
                    "prefix": "Bearer ",
                    "actorJwt": {
                        "audiences": [AUDIENCE],
                        "expirationSeconds": ACTOR_TOKEN_SECONDS,
                    },
                }],
            },
        },
    })
}

/// The name of a team's external authorisation filter.
fn authz_filter(team: &Name) -> String {
    format!("ext_authz_{team}")
}

/// The name of the cluster of a team's session driver.
fn driver_cluster(team: &Name) -> String {
    format!("driver_{team}")
}

fn driver_host(team: &Name) -> String {
    format!("{DRIVER_SERVICE}.tenir-runs-{team}.svc")
}

/// Text as a regular expression that matches it alone. A [`Name`] holds
/// lowercase letters, digits and `-` only, so a team's or an agent's name
/// comes out unchanged; anything else is escaped all the same.
fn literal(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if !(c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '/') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn file_source(file: &str) -> Value {
    json!({
        "resource_api_version": "V3",
        "path_config_source": { "path": format!("{CONFIG_DIR}/{file}"), "watched_directory": { "path": CONFIG_DIR } },
    })
}

fn bootstrap() -> Value {
    json!({
        "node": { "id": ACCOUNT, "cluster": NAMESPACE },
        "admin": { "address": { "socket_address": { "address": "127.0.0.1", "port_value": 9901 } } },
        "layered_runtime": { "layers": [{
            "name": "static",
            "static_layer": {
                "re2.max_program_size.error_level": REGEX_PROGRAM_SIZE,
                "re2.max_program_size.warn_level": REGEX_PROGRAM_SIZE,
            },
        }] },
        "dynamic_resources": {
            "lds_config": file_source("lds.yaml"),
            "cds_config": file_source("cds.yaml"),
        },
    })
}

/// A secret read from a credential bundle that the kubelet writes and
/// rotates: the file source watches the directory, as Agent Substrate's own
/// router does.
fn secret(name: &str, dir: &str) -> Value {
    json!({
        "resources": [{
            "@type": format!("{TYPE_URL}/envoy.extensions.transport_sockets.tls.v3.Secret"),
            "name": name,
            "tls_certificate": {
                "certificate_chain": { "filename": format!("{dir}/credential-bundle.pem") },
                "private_key": { "filename": format!("{dir}/credential-bundle.pem") },
                "watched_directory": { "path": dir },
            },
        }],
    })
}

fn listeners(teams: &BTreeSet<&Name>, issuer: &str, substrate: &str) -> Value {
    let mut filters = vec![
        // What a caller sent that only the door, a driver or Envoy may set
        // goes first: the target, the route's mark, and every `x-envoy-*`
        // header, so that no caller sets a timeout, a retry or the original
        // path.
        json!({
            "name": STRIP_FILTER,
            "typed_config": {
                "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.header_mutation.v3.HeaderMutation"),
                "mutations": { "request_mutations": [
                    { "remove": TARGET_HEADER },
                    { "remove": ROUTE_HEADER },
                    { "remove_on_match": { "key_matcher": { "prefix": "x-envoy-" } } },
                ] },
            },
        }),
        // The route says which agent, and which of its routes: off unless a
        // route turns it on with its own value.
        json!({
            "name": MARK_FILTER,
            "disabled": true,
            "typed_config": {
                "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.header_mutation.v3.HeaderMutation"),
                "mutations": {},
            },
        }),
        json!({
            "name": "envoy.filters.http.jwt_authn",
            "typed_config": {
                "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.jwt_authn.v3.JwtAuthentication"),
                "providers": {
                    // The API server's service account tokens, for pods. Its
                    // keys come from the key relay in this pod, since Envoy
                    // cannot fetch them.
                    "kubernetes": {
                        "issuer": issuer,
                        "audiences": [AUDIENCE],
                        "payload_in_metadata": POD_CLAIMS,
                        "remote_jwks": {
                            "http_uri": {
                                "uri": format!("http://127.0.0.1:{KEY_RELAY_PORT}{KEY_RELAY_PATH}"),
                                "cluster": "key_relay",
                                "timeout": "5s",
                            },
                            "cache_duration": "300s",
                        },
                    },
                    // Agent Substrate's actor tokens, for Tenir's tasks and
                    // agents. Its issuer publishes its own keys.
                    "actor": {
                        "issuer": format!("https://idp.{substrate}.svc"),
                        "audiences": [AUDIENCE],
                        "payload_in_metadata": ACTOR_CLAIMS,
                        "remote_jwks": {
                            "http_uri": {
                                "uri": format!("https://idp.{substrate}.svc/openid/v1/jwks"),
                                "cluster": "idp",
                                "timeout": "5s",
                            },
                            "cache_duration": "300s",
                        },
                    },
                },
                "rules": [{
                    "match": { "prefix": "/" },
                    "requires": { "requires_any": { "requirements": [
                        { "provider_name": "kubernetes" },
                        { "provider_name": "actor" },
                    ] } },
                }],
            },
        }),
    ];
    // One authorisation filter for each team, off until a route turns it on:
    // a request is asked about at its own team's driver and no other's.
    for team in teams {
        filters.push(json!({
            "name": authz_filter(team),
            "disabled": true,
            "typed_config": {
                "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.ext_authz.v3.ExtAuthz"),
                "transport_api_version": "V3",
                "grpc_service": { "envoy_grpc": { "cluster_name": driver_cluster(team) }, "timeout": "3s" },
                // Never a request without the driver's answer.
                "failure_mode_allow": false,
                "metadata_context_namespaces": [CLAIMS_NAMESPACE],
                "status_on_error": { "code": "ServiceUnavailable" },
            },
        }));
    }
    // The driver's answer is held to the route's own team. With no policy
    // the filter refuses every request, so a route that does not open it
    // passes nothing on.
    filters.push(json!({
        "name": TEAM_FILTER,
        "typed_config": {
            "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.rbac.v3.RBAC"),
            "rules": { "action": "ALLOW" },
        },
    }));
    filters.push(router_filter());
    // A team's driver counts the requests in flight for each actor from the
    // requests that finish: the log of a request goes to the driver of the
    // team whose route it took, by the mark that route set.
    let access_log: Vec<Value> = teams
        .iter()
        .map(|team| {
            json!({
                "name": "envoy.access_loggers.http_grpc",
                "filter": { "header_filter": { "header": {
                    "name": ROUTE_HEADER,
                    "string_match": { "prefix": format!("{team}/") },
                } } },
                "typed_config": {
                    "@type": format!("{TYPE_URL}/envoy.extensions.access_loggers.grpc.v3.HttpGrpcAccessLogConfig"),
                    "common_config": {
                        "log_name": format!("door-{team}"),
                        "transport_api_version": "V3",
                        "grpc_service": { "envoy_grpc": { "cluster_name": driver_cluster(team) } },
                    },
                    "additional_request_headers_to_log": ["tenir-session", TARGET_HEADER, ROUTE_HEADER],
                },
            })
        })
        .collect();
    json!({
        "resources": [
            {
                "@type": format!("{TYPE_URL}/envoy.config.listener.v3.Listener"),
                "name": "door",
                "address": { "socket_address": { "address": "0.0.0.0", "port_value": 8443 } },
                "filter_chains": [{
                    "transport_socket": {
                        "name": "envoy.transport_sockets.tls",
                        "typed_config": {
                            "@type": format!("{TYPE_URL}/envoy.extensions.transport_sockets.tls.v3.DownstreamTlsContext"),
                            "common_tls_context": { "tls_certificate_sds_secret_configs": [
                                { "name": "serving", "sds_config": file_source("sds-serving.yaml") },
                            ] },
                        },
                    },
                    "filters": [{
                        "name": "envoy.filters.network.http_connection_manager",
                        "typed_config": {
                            "@type": format!("{TYPE_URL}/envoy.extensions.filters.network.http_connection_manager.v3.HttpConnectionManager"),
                            "stat_prefix": "door",
                            "codec_type": "AUTO",
                            "stream_idle_timeout": format!("{ANSWER_LIMIT_SECONDS}s"),
                            // One spelling of a path, so that a route's
                            // prefix and the `_tenir` lock see what the
                            // agent would: dot segments and repeated slashes
                            // are resolved, and an escaped slash is refused.
                            "normalize_path": true,
                            "merge_slashes": true,
                            "path_with_escaped_slashes_action": "REJECT_REQUEST",
                            "rds": { "route_config_name": "door_routes", "config_source": file_source("rds.yaml") },
                            "access_log": access_log,
                            "http_filters": filters,
                        },
                    }],
                }],
            },
            ready_listener(substrate),
        ],
    })
}

fn router_filter() -> Value {
    json!({
        "name": "envoy.filters.http.router",
        "typed_config": { "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.router.v3.Router") },
    })
}

/// The listener the kubelet's readiness probes call: each issuer's keys,
/// fetched now through the cluster that the token filter fetches them
/// through. It has no route to an agent.
fn ready_listener(substrate: &str) -> Value {
    json!({
        "@type": format!("{TYPE_URL}/envoy.config.listener.v3.Listener"),
        "name": "ready",
        "address": { "socket_address": { "address": "0.0.0.0", "port_value": READY_PORT } },
        "filter_chains": [{
            "filters": [{
                "name": "envoy.filters.network.http_connection_manager",
                "typed_config": {
                    "@type": format!("{TYPE_URL}/envoy.extensions.filters.network.http_connection_manager.v3.HttpConnectionManager"),
                    "stat_prefix": "ready",
                    "codec_type": "AUTO",
                    "route_config": {
                        "name": "ready",
                        "virtual_hosts": [{
                            "name": "ready",
                            "domains": ["*"],
                            "routes": [
                                {
                                    "match": { "path": READY_POD_KEYS },
                                    "route": { "cluster": "key_relay", "prefix_rewrite": KEY_RELAY_PATH, "timeout": "5s" },
                                },
                                {
                                    "match": { "path": READY_ACTOR_KEYS },
                                    "route": {
                                        "cluster": "idp",
                                        "prefix_rewrite": "/openid/v1/jwks",
                                        "host_rewrite_literal": format!("idp.{substrate}.svc"),
                                        "timeout": "5s",
                                    },
                                },
                                {
                                    "match": { "prefix": "/" },
                                    "direct_response": { "status": 404 },
                                },
                            ],
                        }],
                    },
                    "http_filters": [router_filter()],
                },
            }],
        }],
    })
}

/// The cluster of an upstream that Envoy calls over TLS, which the
/// `servicedns` trust bundle verifies by its exact name. `client` has the
/// door present its pod certificate.
fn tls_cluster(name: &str, host: &str, port: u16, client: bool, http2: bool) -> Value {
    let mut common = json!({
        "validation_context": {
            "trusted_ca": { "filename": TRUST_BUNDLE },
            "match_typed_subject_alt_names": [{ "san_type": "DNS", "matcher": { "exact": host } }],
        },
    });
    if client {
        common["tls_certificate_sds_secret_configs"] =
            json!([{ "name": "client", "sds_config": file_source("sds-client.yaml") }]);
    }
    let protocol = if http2 {
        json!({ "http2_protocol_options": {} })
    } else {
        json!({ "http_protocol_options": {} })
    };
    json!({
        "@type": format!("{TYPE_URL}/envoy.config.cluster.v3.Cluster"),
        "name": name,
        "type": "STRICT_DNS",
        "connect_timeout": "5s",
        "load_assignment": {
            "cluster_name": name,
            "endpoints": [{ "lb_endpoints": [
                { "endpoint": { "address": { "socket_address": { "address": host, "port_value": port } } } },
            ] }],
        },
        "typed_extension_protocol_options": {
            "envoy.extensions.upstreams.http.v3.HttpProtocolOptions": {
                "@type": format!("{TYPE_URL}/envoy.extensions.upstreams.http.v3.HttpProtocolOptions"),
                "explicit_http_config": protocol,
            },
        },
        "transport_socket": {
            "name": "envoy.transport_sockets.tls",
            "typed_config": {
                "@type": format!("{TYPE_URL}/envoy.extensions.transport_sockets.tls.v3.UpstreamTlsContext"),
                "sni": host,
                "common_tls_context": common,
            },
        },
    })
}

fn clusters(teams: &BTreeSet<&Name>, substrate: &str) -> Value {
    let router = format!("atenet-router.{substrate}.svc");
    let idp = format!("idp.{substrate}.svc");
    let mut resources = vec![
        // Agent Substrate's router, over mTLS with the door's pod certificate.
        tls_cluster("router", &router, 443, true, false),
        // Agent Substrate's issuer of actor tokens publishes its keys itself.
        tls_cluster("idp", &idp, 443, false, false),
        // The key relay beside Envoy, on the pod's loopback address: the API
        // server's keys, and nobody else's.
        json!({
            "@type": format!("{TYPE_URL}/envoy.config.cluster.v3.Cluster"),
            "name": "key_relay",
            "type": "STATIC",
            "connect_timeout": "2s",
            "load_assignment": {
                "cluster_name": "key_relay",
                "endpoints": [{ "lb_endpoints": [
                    { "endpoint": { "address": { "socket_address": { "address": "127.0.0.1", "port_value": KEY_RELAY_PORT } } } },
                ] }],
            },
        }),
    ];
    // A team's session driver answers the door's questions and receives its
    // access log, on its one port, with the door's certificate.
    for team in teams {
        resources.push(tls_cluster(
            &driver_cluster(team),
            &driver_host(team),
            DRIVER_PORT,
            true,
            true,
        ));
    }
    json!({ "resources": resources })
}

/// What an agent's route turns on: the mark that names the route, the team's
/// authorisation filter, and the check that the driver's answer names an
/// actor of `team`.
fn agent_route_filters(team: &Name, mark: &str) -> Value {
    json!({
        MARK_FILTER: {
            "@type": format!("{TYPE_URL}/envoy.config.route.v3.FilterConfig"),
            "config": {
                "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.header_mutation.v3.HeaderMutationPerRoute"),
                "mutations": { "request_mutations": [{ "append": {
                    "header": { "key": ROUTE_HEADER, "value": mark },
                    "append_action": "OVERWRITE_IF_EXISTS_OR_ADD",
                } }] },
            },
        },
        authz_filter(team): {
            "@type": format!("{TYPE_URL}/envoy.config.route.v3.FilterConfig"),
            "config": {
                "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.ext_authz.v3.ExtAuthzPerRoute"),
                "check_settings": {},
            },
        },
        TEAM_FILTER: {
            "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.rbac.v3.RBACPerRoute"),
            "rbac": { "rules": {
                "action": "ALLOW",
                "policies": { "own-team": {
                    // One value, an actor of this team: two values would
                    // read as one, joined by a comma, which the pattern
                    // refuses.
                    "permissions": [{ "header": {
                        "name": TARGET_HEADER,
                        "string_match": { "safe_regex": { "regex": format!("{}/{NAME_PATTERN}", literal(team.as_str())) } },
                    } }],
                    "principals": [{ "any": true }],
                } },
            } },
        },
    })
}

/// A route that passes nothing on: the team check is off, since there is no
/// actor to hold.
fn closed_route_filters() -> Value {
    json!({
        TEAM_FILTER: { "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.rbac.v3.RBACPerRoute") },
    })
}

fn regex_match(pattern: String) -> Value {
    json!({ "safe_regex": { "regex": pattern } })
}

/// The routes of one agent, in the order Envoy tries them.
fn agent_routes(agent: &Agent) -> Vec<Value> {
    let team = &agent.team;
    let base = format!(
        "/{}/{}/",
        literal(team.as_str()),
        literal(agent.name.as_str())
    );
    let serving = format!("{team}/{}", agent.name);
    let candidate = format!("{serving}/{CANDIDATE}");
    // `_` may come escaped; the path's normalisation is not counted on to
    // decode it.
    let underscore = "(_|%5[Ff])";
    let reserved = &RESERVED[1..];
    let candidate_word = &CANDIDATE[1..];
    let version = format!("{base}{CANDIDATE}/{NAME_PATTERN}/");
    let timeout = format!("{}s", agent.answer_seconds);
    // What a wrong driver would let through on a reserved path.
    let refused = json!({ "status": 502, "body": { "inline_string": "the session driver answers this call itself\n" } });
    vec![
        // The driver's own calls on a candidate session: never passed on.
        json!({
            "match": regex_match(format!("{version}{underscore}{reserved}.*")),
            "direct_response": refused,
            "typed_per_filter_config": agent_route_filters(team, &candidate),
        }),
        // A session on the version the path names, which the driver checks
        // the agent's file holds and only the scenario account may open.
        json!({
            "match": regex_match(format!("{version}.*")),
            "route": {
                "cluster": "router",
                "regex_rewrite": { "pattern": { "regex": format!("^{version}") }, "substitution": "/" },
                "timeout": timeout,
            },
            "typed_per_filter_config": agent_route_filters(team, &candidate),
        }),
        // Any other path under `_candidate` names no version.
        json!({
            "match": regex_match(format!("{base}{underscore}{candidate_word}.*")),
            "direct_response": { "status": 404, "body": { "inline_string": "no such version\n" } },
            "typed_per_filter_config": closed_route_filters(),
        }),
        // The driver's own calls on a session: never passed on.
        json!({
            "match": regex_match(format!("{base}{underscore}{reserved}.*")),
            "direct_response": refused,
            "typed_per_filter_config": agent_route_filters(team, &serving),
        }),
        // The agent.
        json!({
            "match": { "prefix": format!("/{team}/{}/", agent.name) },
            "route": { "cluster": "router", "prefix_rewrite": "/", "timeout": timeout },
            "typed_per_filter_config": agent_route_filters(team, &serving),
        }),
    ]
}

fn routes(agents: &[Agent]) -> Value {
    let mut routes: Vec<Value> = agents.iter().flat_map(agent_routes).collect();
    routes.push(json!({
        "match": { "prefix": "/" },
        "direct_response": { "status": 404, "body": { "inline_string": "no such agent\n" } },
        "typed_per_filter_config": closed_route_filters(),
    }));
    json!({
        "resources": [{
            "@type": format!("{TYPE_URL}/envoy.config.route.v3.RouteConfiguration"),
            "name": "door_routes",
            "virtual_hosts": [{ "name": SERVICE, "domains": ["*"], "routes": routes }],
        }],
    })
}

/// A value as YAML, in one stable form, a long line staying one line.
fn yaml(value: &Value) -> String {
    let options = serde_saphyr::ser_options! { folded_wrap_chars: usize::MAX };
    let mut text = serde_saphyr::to_string_with_options(value, options)
        .unwrap_or_else(|e| unreachable!("a JSON value is YAML: {e}"));
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(team: &str, name: &str, seconds: u64, callers: &[&str]) -> Agent {
        Agent {
            team: Name::new(team).unwrap(),
            name: Name::new(name).unwrap(),
            answer_seconds: seconds,
            callers: callers.iter().map(|c| Caller::parse(c).unwrap()).collect(),
        }
    }

    fn two() -> Vec<Agent> {
        vec![
            agent("claims", "triage-helper", 60, &["pod:helpdesk/portal"]),
            agent("growth", "release-helper", 300, &["claims/escalations"]),
            agent("growth", "second-agent", 30, &["growth/release-notes"]),
        ]
    }

    fn file(config: &Config, name: &str) -> Value {
        serde_saphyr::from_str(&config.files[name]).unwrap_or_else(|e| panic!("{name}: {e}"))
    }

    fn resources(config: &Config, name: &str) -> Vec<Value> {
        file(config, name)["resources"].as_array().unwrap().clone()
    }

    fn named<'a>(list: &'a [Value], name: &str) -> &'a Value {
        list.iter()
            .find(|r| r["name"] == name)
            .unwrap_or_else(|| panic!("no {name} in {list:#?}"))
    }

    fn manager(config: &Config) -> Value {
        named(&resources(config, "lds.yaml"), "door")["filter_chains"][0]["filters"][0]
            ["typed_config"]
            .clone()
    }

    fn http_filters(config: &Config) -> Vec<Value> {
        manager(config)["http_filters"].as_array().unwrap().clone()
    }

    fn route_list(config: &Config) -> Vec<Value> {
        resources(config, "rds.yaml")[0]["virtual_hosts"][0]["routes"]
            .as_array()
            .unwrap()
            .clone()
    }

    fn full(pattern: &str) -> regex::Regex {
        regex::Regex::new(&format!("^(?:{pattern})$")).unwrap()
    }

    /// The route Envoy picks for a path: the first whose prefix the path
    /// has, or whose regular expression matches the whole path without its
    /// query.
    fn pick<'a>(routes: &'a [Value], path: &str) -> &'a Value {
        let bare = path.split('?').next().unwrap();
        routes
            .iter()
            .find(|r| {
                let m = &r["match"];
                if let Some(prefix) = m["prefix"].as_str() {
                    path.starts_with(prefix)
                } else if let Some(regex) = m["safe_regex"]["regex"].as_str() {
                    full(regex).is_match(bare)
                } else {
                    panic!("a match of another kind: {m}")
                }
            })
            .unwrap_or_else(|| panic!("no route for {path}"))
    }

    /// The path the router sends on, after the route's rewrite.
    fn rewritten(route: &Value, path: &str) -> String {
        let to = &route["route"];
        if let Some(prefix) = route["match"]["prefix"].as_str() {
            format!(
                "{}{}",
                to["prefix_rewrite"].as_str().unwrap(),
                &path[prefix.len()..]
            )
        } else {
            let rewrite = &to["regex_rewrite"];
            regex::Regex::new(rewrite["pattern"]["regex"].as_str().unwrap())
                .unwrap()
                .replace_all(path, rewrite["substitution"].as_str().unwrap())
                .into_owned()
        }
    }

    fn team_pattern(route: &Value) -> Option<String> {
        let policy =
            &route["typed_per_filter_config"][TEAM_FILTER]["rbac"]["rules"]["policies"]["own-team"];
        policy["permissions"][0]["header"]["string_match"]["safe_regex"]["regex"]
            .as_str()
            .map(str::to_owned)
    }

    #[test]
    fn a_serving_route_for_each_agent_and_a_404_for_the_rest() {
        let routes = route_list(&config(&two(), "ate-system", DEFAULT_ISSUER));
        let prefixes: Vec<&str> = routes
            .iter()
            .filter_map(|r| r["match"]["prefix"].as_str())
            .collect();
        assert_eq!(
            prefixes,
            [
                "/claims/triage-helper/",
                "/growth/release-helper/",
                "/growth/second-agent/",
                "/"
            ]
        );
        assert_eq!(routes.len(), 3 * 5 + 1, "five routes for each agent");
        for (path, timeout) in [
            ("/claims/triage-helper/x", "60s"),
            ("/growth/release-helper/x", "300s"),
            ("/growth/second-agent/x", "30s"),
        ] {
            let route = pick(&routes, path);
            assert_eq!(route["route"]["cluster"], "router");
            assert_eq!(
                route["route"]["timeout"], timeout,
                "the agent's answer time"
            );
            assert_eq!(rewritten(route, path), "/x", "the door strips the prefix");
        }
        let last = routes.last().unwrap();
        assert_eq!(last["direct_response"]["status"], 404);
        assert!(last.get("route").is_none());
        assert_eq!(pick(&routes, "/growth/other/x"), last);
        assert_eq!(pick(&routes, "/growth/release-helper"), last);
    }

    #[test]
    fn a_candidate_route_for_each_agent_takes_any_version_it_could_name() {
        let routes = route_list(&config(&two(), "ate-system", DEFAULT_ISSUER));
        for (agent, timeout) in [
            ("claims/triage-helper", "60s"),
            ("growth/release-helper", "300s"),
            ("growth/second-agent", "30s"),
        ] {
            for version in ["v1", "v1a2b3c4d", "0", &"a".repeat(63)] {
                let path = format!("/{agent}/_candidate/{version}/chat?x=1");
                let route = pick(&routes, &path);
                assert_eq!(route["route"]["cluster"], "router", "{path}");
                assert_eq!(route["route"]["timeout"], timeout);
                assert_eq!(rewritten(route, &path), "/chat?x=1", "{path}");
                let mark = &route["typed_per_filter_config"][MARK_FILTER]["config"]["mutations"]["request_mutations"]
                    [0]["append"]["header"];
                assert_eq!(mark["key"], ROUTE_HEADER);
                assert_eq!(mark["value"], format!("{agent}/_candidate"));
                // The version is the segment after the route's prefix.
                let rest = path.strip_prefix(&format!("/{agent}/_candidate/")).unwrap();
                assert_eq!(rest.split('/').next().unwrap(), version);
            }
            // What is not a version's name never reaches the agent: not on
            // the candidate route, nor on the serving one.
            for path in [
                format!("/{agent}/_candidate/V1/chat"),
                format!("/{agent}/_candidate/-v1/chat"),
                format!("/{agent}/_candidate/v1"),
                format!("/{agent}/_candidate/"),
                format!("/{agent}/_candidates/v1/chat"),
                format!("/{agent}/%5Fcandidate/v1/chat"),
            ] {
                let route = pick(&routes, &path);
                assert!(route.get("route").is_none(), "{path}: {route}");
                assert_eq!(route["direct_response"]["status"], 404, "{path}");
            }
        }
    }

    #[test]
    fn the_driver_s_own_calls_never_reach_the_agent() {
        let routes = route_list(&config(&two(), "ate-system", DEFAULT_ISSUER));
        for agent in ["claims/triage-helper", "growth/release-helper"] {
            for path in [
                format!("/{agent}/_tenir/session"),
                format!("/{agent}/_tenir/suspend"),
                format!("/{agent}/_tenir"),
                format!("/{agent}/_tenir/"),
                format!("/{agent}/_tenirx"),
                format!("/{agent}/%5Ftenir/session"),
                format!("/{agent}/%5ftenir/session"),
                format!("/{agent}/_tenir/session?x=1"),
                format!("/{agent}/_candidate/v1/_tenir/suspend"),
                format!("/{agent}/_candidate/v1/_tenir/session"),
                format!("/{agent}/_candidate/v1/%5Ftenir/suspend"),
            ] {
                let route = pick(&routes, &path);
                assert!(route.get("route").is_none(), "{path} is passed on: {route}");
                assert_eq!(route["direct_response"]["status"], 502, "{path}");
                // The driver is still asked: it answers these calls itself.
                let team = agent.split('/').next().unwrap();
                assert!(
                    route["typed_per_filter_config"]
                        .get(format!("ext_authz_{team}"))
                        .is_some(),
                    "{path}"
                );
            }
            // A path that only looks like one is the agent's.
            let path = format!("/{agent}/x/_tenir/y");
            assert_eq!(pick(&routes, &path)["route"]["cluster"], "router");
        }
    }

    #[test]
    fn every_route_to_an_agent_asks_its_own_team_s_driver_and_holds_the_answer_to_that_team() {
        let config = config(&two(), "ate-system", DEFAULT_ISSUER);
        let routes = route_list(&config);
        let mut asked = 0;
        for route in &routes {
            let per = &route["typed_per_filter_config"];
            let authz: Vec<&String> = per
                .as_object()
                .unwrap()
                .keys()
                .filter(|k| k.starts_with("ext_authz_"))
                .collect();
            let Some(pattern) = team_pattern(route) else {
                // A route that opens no team check passes nothing on.
                assert!(route.get("route").is_none(), "{route}");
                assert!(authz.is_empty(), "{route}");
                assert!(per[TEAM_FILTER].get("rbac").is_none());
                continue;
            };
            asked += 1;
            assert_eq!(authz.len(), 1, "{route}");
            let team = authz[0].strip_prefix("ext_authz_").unwrap();
            let own = &per[authz[0].as_str()];
            assert_eq!(
                own["@type"],
                "type.googleapis.com/envoy.config.route.v3.FilterConfig"
            );
            assert_eq!(
                own["config"]["@type"],
                "type.googleapis.com/envoy.extensions.filters.http.ext_authz.v3.ExtAuthzPerRoute"
            );
            let mark =
                per[MARK_FILTER]["config"]["mutations"]["request_mutations"][0]["append"]["header"]
                    ["value"]
                    .as_str()
                    .unwrap();
            assert!(mark.starts_with(&format!("{team}/")), "{mark}");
            let held = full(&pattern);
            let other = if team == "growth" { "claims" } else { "growth" };
            assert!(held.is_match(&format!("{team}/release-helper--9c41f0d2")));
            assert!(held.is_match(&format!("{team}/x")));
            for wrong in [
                format!("{other}/release-helper--9c41f0d2"),
                format!("{team}/"),
                format!("{team}/a,{other}/b"),
                format!("{team}/a, {team}/b"),
                format!("{team}/../{other}/b"),
                format!("{team}/a/b"),
                format!("{team}x/a"),
                format!("x{team}/a"),
                format!("{team}/-a"),
                format!("{team}/A"),
            ] {
                assert!(!held.is_match(&wrong), "{pattern} lets {wrong} through");
            }
            assert_eq!(
                per[TEAM_FILTER]["rbac"]["rules"]["policies"]["own-team"]["principals"],
                serde_json::json!([{ "any": true }])
            );
        }
        assert_eq!(asked, 3 * 4, "four routes of each agent ask its driver");
        // Without a route's own policy, the filter refuses.
        let filters = http_filters(&config);
        let team = named(&filters, TEAM_FILTER);
        assert_eq!(
            team["typed_config"]["@type"],
            "type.googleapis.com/envoy.extensions.filters.http.rbac.v3.RBAC"
        );
        assert_eq!(
            team["typed_config"]["rules"],
            serde_json::json!({ "action": "ALLOW" })
        );
        assert!(team.get("disabled").is_none());
    }

    #[test]
    fn the_filters_in_order_and_each_team_s_driver_off_until_a_route_asks() {
        let config = config(&two(), "ate-system", DEFAULT_ISSUER);
        let filters = http_filters(&config);
        let order: Vec<&str> = filters
            .iter()
            .map(|f| f["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            order,
            [
                STRIP_FILTER,
                MARK_FILTER,
                "envoy.filters.http.jwt_authn",
                "ext_authz_claims",
                "ext_authz_growth",
                TEAM_FILTER,
                "envoy.filters.http.router"
            ],
            "the caller's headers go, the route marks, the token is checked, the driver is asked, its answer is held to the team, then the router"
        );
        assert_eq!(named(&filters, MARK_FILTER)["disabled"], true);
        for team in ["claims", "growth"] {
            let filter = named(&filters, &format!("ext_authz_{team}"));
            assert_eq!(filter["disabled"], true);
            let authz = &filter["typed_config"];
            assert_eq!(
                authz["grpc_service"]["envoy_grpc"]["cluster_name"],
                format!("driver_{team}")
            );
            assert_eq!(
                authz["failure_mode_allow"], false,
                "never a request without the driver's answer"
            );
            assert_eq!(authz["status_on_error"]["code"], "ServiceUnavailable");
            assert_eq!(
                authz["metadata_context_namespaces"],
                serde_json::json!([CLAIMS_NAMESPACE]),
                "the driver sees the token's claims"
            );
        }
        let manager = manager(&config);
        assert_eq!(manager["normalize_path"], true);
        assert_eq!(manager["merge_slashes"], true);
        assert_eq!(
            manager["path_with_escaped_slashes_action"],
            "REJECT_REQUEST"
        );
    }

    #[test]
    fn a_caller_cannot_steer_the_door_with_headers() {
        let config = config(&two(), "ate-system", DEFAULT_ISSUER);
        let filters = http_filters(&config);
        let strip = &filters[0];
        assert_eq!(strip["name"], STRIP_FILTER);
        assert!(strip.get("disabled").is_none(), "on every route");
        assert_eq!(
            strip["typed_config"]["@type"],
            "type.googleapis.com/envoy.extensions.filters.http.header_mutation.v3.HeaderMutation"
        );
        assert_eq!(
            strip["typed_config"]["mutations"]["request_mutations"],
            serde_json::json!([
                { "remove": "ate-target-actor" },
                { "remove": "tenir-door-route" },
                { "remove_on_match": { "key_matcher": { "prefix": "x-envoy-" } } },
            ])
        );
        // Only a driver's answer sets the target: nothing in the door's
        // files writes it, and only the route writes the mark.
        let lds = &config.files["lds.yaml"];
        assert_eq!(
            lds.matches("ate-target-actor").count(),
            1 + 2,
            "dropped once, and logged once for each of the two teams: {lds}"
        );
        let rds = &config.files["rds.yaml"];
        assert!(
            !rds.contains("key: ate-target-actor"),
            "no route sets the target"
        );
        assert!(!rds.contains("x-envoy"), "{rds}");
        assert!(!lds.contains("x-envoy-original-path"), "{lds}");
    }

    #[test]
    fn each_issuer_s_claims_reach_the_driver_under_a_key_of_its_own() {
        let config = config(
            &two(),
            "ate-system",
            "https://container.example/clusters/lab",
        );
        let filters = http_filters(&config);
        let jwt = &named(&filters, "envoy.filters.http.jwt_authn")["typed_config"];
        let providers = &jwt["providers"];
        assert_eq!(providers.as_object().unwrap().len(), 2);
        assert_eq!(
            providers["kubernetes"]["issuer"],
            "https://container.example/clusters/lab"
        );
        assert_eq!(providers["actor"]["issuer"], "https://idp.ate-system.svc");
        assert_eq!(providers["kubernetes"]["payload_in_metadata"], POD_CLAIMS);
        assert_eq!(providers["actor"]["payload_in_metadata"], ACTOR_CLAIMS);
        assert_ne!(POD_CLAIMS, ACTOR_CLAIMS);
        for provider in ["kubernetes", "actor"] {
            assert_eq!(
                providers[provider]["audiences"],
                serde_json::json!([AUDIENCE])
            );
            assert!(
                providers[provider].get("forward").is_none(),
                "the token is not passed on to the agent"
            );
        }
        assert_eq!(
            providers["actor"]["remote_jwks"]["http_uri"]["uri"],
            "https://idp.ate-system.svc/openid/v1/jwks"
        );
        assert_eq!(
            providers["actor"]["remote_jwks"]["http_uri"]["cluster"],
            "idp"
        );
        assert_eq!(
            jwt["rules"],
            serde_json::json!([{
                "match": { "prefix": "/" },
                "requires": { "requires_any": { "requirements": [
                    { "provider_name": "kubernetes" },
                    { "provider_name": "actor" },
                ] } },
            }]),
            "a request with neither token is refused for every path"
        );
    }

    #[test]
    fn the_api_server_s_keys_come_from_the_door_s_own_pod_and_never_from_a_driver() {
        let config = config(&two(), "ate-system", DEFAULT_ISSUER);
        let filters = http_filters(&config);
        let kubernetes = &named(&filters, "envoy.filters.http.jwt_authn")["typed_config"]["providers"]
            ["kubernetes"]["remote_jwks"]["http_uri"];
        assert_eq!(kubernetes["uri"], "http://127.0.0.1:9002/k8s/jwks");
        assert_eq!(kubernetes["cluster"], "key_relay");
        let clusters = resources(&config, "cds.yaml");
        let relay = named(&clusters, "key_relay");
        assert_eq!(relay["type"], "STATIC");
        assert_eq!(
            relay["load_assignment"]["endpoints"],
            serde_json::json!([{ "lb_endpoints": [
                { "endpoint": { "address": { "socket_address": { "address": "127.0.0.1", "port_value": 9002 } } } },
            ] }])
        );
        // Every cluster that reaches a driver is that team's driver alone,
        // and no key request goes to it.
        for cluster in &clusters {
            let name = cluster["name"].as_str().unwrap();
            let hosts: Vec<&str> = cluster["load_assignment"]["endpoints"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|e| e["lb_endpoints"].as_array().unwrap())
                .map(|e| {
                    e["endpoint"]["address"]["socket_address"]["address"]
                        .as_str()
                        .unwrap()
                })
                .collect();
            if hosts.iter().any(|h| h.contains(DRIVER_SERVICE)) {
                let team = name.strip_prefix("driver_").unwrap_or_else(|| {
                    panic!("{name} reaches a driver and is no team's driver cluster")
                });
                assert_eq!(hosts, [format!("session-driver.tenir-runs-{team}.svc")]);
            }
        }
        assert!(!config.files["cds.yaml"].contains("jwks_relay"));
        // The relay's invocation names the same address.
        assert_eq!(
            config.relay,
            [
                "key-relay",
                "--listen",
                "127.0.0.1:9002",
                "--jwks-url",
                "https://kubernetes.default.svc/openid/v1/jwks",
                "--issuer",
                DEFAULT_ISSUER
            ]
        );
        assert_eq!(KEY_RELAY[2], format!("127.0.0.1:{KEY_RELAY_PORT}"));
    }

    #[test]
    fn a_driver_has_one_port_and_is_who_its_name_says() {
        let config = config(&two(), "ate-system", DEFAULT_ISSUER);
        let clusters = resources(&config, "cds.yaml");
        for team in ["claims", "growth"] {
            let driver = named(&clusters, &format!("driver_{team}"));
            let endpoint = &driver["load_assignment"]["endpoints"][0]["lb_endpoints"][0]["endpoint"]
                ["address"]["socket_address"];
            assert_eq!(
                endpoint["address"],
                format!("session-driver.tenir-runs-{team}.svc")
            );
            assert_eq!(endpoint["port_value"], 9001);
            let options = &driver["typed_extension_protocol_options"]["envoy.extensions.upstreams.http.v3.HttpProtocolOptions"];
            assert!(
                options["explicit_http_config"]["http2_protocol_options"].is_object(),
                "gRPC is HTTP/2"
            );
            let tls = &driver["transport_socket"]["typed_config"];
            assert_eq!(tls["sni"], format!("session-driver.tenir-runs-{team}.svc"));
            assert_eq!(
                tls["common_tls_context"]["validation_context"]["match_typed_subject_alt_names"],
                serde_json::json!([{ "san_type": "DNS", "matcher": { "exact": format!("session-driver.tenir-runs-{team}.svc") } }]),
                "the driver is who its name says, exactly"
            );
            assert_eq!(
                tls["common_tls_context"]["tls_certificate_sds_secret_configs"][0]["name"],
                "client",
                "the door shows its certificate to the driver"
            );
        }
        for text in config.files.values() {
            assert!(!text.contains("9003"), "{text}");
            assert!(!text.contains("safe_regex: {regex: session-driver"));
        }
        let ports: BTreeSet<u64> = clusters
            .iter()
            .filter(|c| c["name"].as_str().unwrap().starts_with("driver_"))
            .map(|c| {
                c["load_assignment"]["endpoints"][0]["lb_endpoints"][0]["endpoint"]["address"]
                    ["socket_address"]["port_value"]
                    .as_u64()
                    .unwrap()
            })
            .collect();
        assert_eq!(ports, BTreeSet::from([u64::from(DRIVER_PORT)]));
    }

    #[test]
    fn the_access_log_goes_to_the_driver_of_the_route_s_team() {
        let config = config(&two(), "ate-system", DEFAULT_ISSUER);
        let manager = manager(&config);
        let logs = manager["access_log"].as_array().unwrap();
        assert_eq!(logs.len(), 2);
        for (log, team) in logs.iter().zip(["claims", "growth"]) {
            assert_eq!(log["name"], "envoy.access_loggers.http_grpc");
            assert_eq!(
                log["typed_config"]["common_config"]["grpc_service"]["envoy_grpc"]["cluster_name"],
                format!("driver_{team}")
            );
            assert_eq!(
                log["filter"],
                serde_json::json!({ "header_filter": { "header": {
                    "name": ROUTE_HEADER,
                    "string_match": { "prefix": format!("{team}/") },
                } } }),
                "decided by the mark that the route sets, which a caller cannot"
            );
            assert_eq!(
                log["typed_config"]["additional_request_headers_to_log"],
                serde_json::json!(["tenir-session", "ate-target-actor", "tenir-door-route"])
            );
        }
    }

    #[test]
    fn the_readiness_listener_fetches_each_issuer_s_keys_and_reaches_no_agent() {
        let config = config(&two(), "ate-system", DEFAULT_ISSUER);
        let listeners = resources(&config, "lds.yaml");
        let ready = named(&listeners, "ready");
        assert_eq!(
            ready["address"]["socket_address"]["port_value"],
            u64::from(READY_PORT)
        );
        let manager = &ready["filter_chains"][0]["filters"][0]["typed_config"];
        assert!(
            ready["filter_chains"][0].get("transport_socket").is_none(),
            "the kubelet probes over plain HTTP"
        );
        assert_eq!(
            manager["http_filters"]
                .as_array()
                .unwrap()
                .iter()
                .map(|f| f["name"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["envoy.filters.http.router"]
        );
        let routes = manager["route_config"]["virtual_hosts"][0]["routes"]
            .as_array()
            .unwrap();
        let to: Vec<(&str, &str, &str)> = routes
            .iter()
            .filter(|r| r.get("route").is_some())
            .map(|r| {
                (
                    r["match"]["path"].as_str().unwrap(),
                    r["route"]["cluster"].as_str().unwrap(),
                    r["route"]["prefix_rewrite"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            to,
            [
                (READY_POD_KEYS, "key_relay", "/k8s/jwks"),
                (READY_ACTOR_KEYS, "idp", "/openid/v1/jwks")
            ],
            "nothing on this listener reaches the router"
        );
        assert_eq!(routes.last().unwrap()["direct_response"]["status"], 404);
        assert!(manager.get("rds").is_none());
    }

    #[test]
    fn the_router_is_called_over_mtls_with_the_door_s_pod_certificate() {
        let config = config(&two(), "ate-system", DEFAULT_ISSUER);
        let clusters = resources(&config, "cds.yaml");
        let router = named(&clusters, "router");
        let endpoint = &router["load_assignment"]["endpoints"][0]["lb_endpoints"][0]["endpoint"]["address"]
            ["socket_address"];
        assert_eq!(endpoint["address"], "atenet-router.ate-system.svc");
        assert_eq!(endpoint["port_value"], 443);
        let tls = &router["transport_socket"]["typed_config"]["common_tls_context"];
        assert_eq!(
            tls["tls_certificate_sds_secret_configs"][0]["name"],
            "client"
        );
        assert_eq!(
            tls["tls_certificate_sds_secret_configs"][0]["sds_config"]["path_config_source"]["path"],
            "/etc/door/sds-client.yaml"
        );
        assert_eq!(
            tls["validation_context"]["match_typed_subject_alt_names"][0]["matcher"]["exact"],
            "atenet-router.ate-system.svc"
        );
        assert_eq!(
            tls["validation_context"]["trusted_ca"]["filename"],
            TRUST_BUNDLE
        );
        let idp = named(&clusters, "idp");
        assert!(
            idp["transport_socket"]["typed_config"]["common_tls_context"]
                .get("tls_certificate_sds_secret_configs")
                .is_none(),
            "the issuer's keys are public: no client certificate"
        );
        // The certificate is the kubelet's, and rotates: the secret is read
        // from files, and the directory is watched.
        let client = &resources(&config, "sds-client.yaml")[0];
        assert_eq!(client["name"], "client");
        assert_eq!(
            client["tls_certificate"]["watched_directory"]["path"],
            "/run/door/client"
        );
        assert_eq!(
            client["tls_certificate"]["certificate_chain"]["filename"],
            "/run/door/client/credential-bundle.pem"
        );
        let serving = &resources(&config, "sds-serving.yaml")[0];
        assert_eq!(serving["name"], "serving");
        assert_eq!(
            serving["tls_certificate"]["watched_directory"]["path"],
            "/run/door/serving"
        );
    }

    #[test]
    fn every_file_the_door_reads_is_watched_so_that_a_change_reloads_without_a_restart() {
        let config = config(&two(), "ate-system", DEFAULT_ISSUER);
        let bootstrap = file(&config, "bootstrap.yaml");
        for source in ["lds_config", "cds_config"] {
            let source = &bootstrap["dynamic_resources"][source]["path_config_source"];
            assert_eq!(source["watched_directory"]["path"], "/etc/door", "{source}");
        }
        let manager = manager(&config);
        assert_eq!(
            manager["rds"]["config_source"]["path_config_source"]["watched_directory"]["path"],
            "/etc/door"
        );
        assert_eq!(
            bootstrap["admin"]["address"]["socket_address"]["address"], "127.0.0.1",
            "the admin interface is for the pod alone"
        );
        let paths: BTreeSet<String> = config
            .files
            .values()
            .flat_map(|text| {
                text.lines()
                    .filter_map(|l| l.trim().strip_prefix("path: "))
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .collect();
        for path in &paths {
            assert!(
                path.starts_with("/etc/door")
                    || path.starts_with("/run/door/")
                    || path.starts_with("/ready/"),
                "{path} is not under what the pod mounts"
            );
        }
    }

    #[test]
    fn the_longest_names_keep_every_pattern_within_what_envoy_allows() {
        let team = "t".repeat(Name::MAX);
        let name = "a".repeat(tenir_record::agent::AGENT_NAME_MAX);
        let config = config(
            &[agent(&team, &name, 30, &[])],
            "ate-system",
            DEFAULT_ISSUER,
        );
        let rds = &config.files["rds.yaml"];
        let patterns: Vec<&str> = rds
            .lines()
            .filter_map(|l| l.trim().strip_prefix("regex: "))
            .collect();
        assert_eq!(
            patterns.len(),
            4 + 1 + 4,
            "four matches, one rewrite, four team checks"
        );
        for pattern in patterns {
            // RE2 compiles a literal character to one instruction and each
            // class, group or repetition here to a few: a pattern this long
            // stays far below the limit the bootstrap sets.
            assert!(pattern.len() < 200, "{pattern}");
            assert!(!pattern.contains('{'), "no bounded repetition: {pattern}");
        }
        let bootstrap = file(&config, "bootstrap.yaml");
        let layer = &bootstrap["layered_runtime"]["layers"][0]["static_layer"];
        assert_eq!(layer["re2.max_program_size.error_level"], 1000);
    }

    #[test]
    fn a_name_cannot_hold_what_a_path_or_a_pattern_would_read_otherwise() {
        for bad in [
            "a.b", "a/b", "a(b", "a*", "a+b", "a%2f", "a?b", "a b", "A", "a_b", "-a",
        ] {
            assert!(Name::new(bad).is_err(), "{bad} is a name");
        }
        for good in ["growth", "release-helper", "v1a2b3c4d", "0"] {
            assert_eq!(literal(good), good);
            assert!(full(NAME_PATTERN).is_match(good));
        }
        // Were one to come, it would be escaped.
        assert_eq!(literal("a.b(c)"), "a\\.b\\(c\\)");
        assert!(full(&literal("a.b")).is_match("a.b"));
        assert!(!full(&literal("a.b")).is_match("axb"));
    }

    #[test]
    fn without_an_agent_the_door_holds_no_team_and_answers_404() {
        let config = config(&[], "ate-system", DEFAULT_ISSUER);
        let filters = http_filters(&config);
        assert_eq!(
            filters
                .iter()
                .map(|f| f["name"].as_str().unwrap())
                .collect::<Vec<_>>(),
            [
                STRIP_FILTER,
                MARK_FILTER,
                "envoy.filters.http.jwt_authn",
                TEAM_FILTER,
                "envoy.filters.http.router"
            ]
        );
        let routes = route_list(&config);
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0]["direct_response"]["status"], 404);
        let clusters = resources(&config, "cds.yaml");
        let names: Vec<&str> = clusters
            .iter()
            .map(|c| c["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["router", "idp", "key_relay"]);
        assert!(
            config.callers.is_empty(),
            "nobody may reach a door with no agent"
        );
    }

    #[test]
    fn who_may_reach_the_door() {
        let config = config(&two(), "ate-system", DEFAULT_ISSUER);
        assert_eq!(
            config.callers,
            [
                "ate-system",
                "helpdesk",
                "tenir-runs-claims",
                "tenir-runs-growth"
            ],
            "the egress gateway, the pods an agent names, and the teams' own runs"
        );
    }

    #[test]
    fn the_files_are_the_same_every_time_and_read_back() {
        let a = config(&two(), "ate-system", DEFAULT_ISSUER);
        let b = config(&two(), "ate-system", DEFAULT_ISSUER);
        assert_eq!(a, b);
        let names: Vec<&str> = a.files.keys().map(String::as_str).collect();
        assert_eq!(
            names,
            [
                "bootstrap.yaml",
                "cds.yaml",
                "lds.yaml",
                "rds.yaml",
                "sds-client.yaml",
                "sds-serving.yaml"
            ]
        );
        for (name, text) in &a.files {
            assert!(text.ends_with('\n'), "{name}");
            let _: Value = serde_saphyr::from_str(text).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
        // A new agent changes the routes, and the listener only if it brings a team.
        let mut more = two();
        more.push(agent("growth", "third-agent", 30, &[]));
        let c = config(&more, "ate-system", DEFAULT_ISSUER);
        assert_ne!(a.files["rds.yaml"], c.files["rds.yaml"]);
        assert_eq!(a.files["lds.yaml"], c.files["lds.yaml"]);
        assert_eq!(a.files["cds.yaml"], c.files["cds.yaml"]);
        assert_eq!(a.files["bootstrap.yaml"], c.files["bootstrap.yaml"]);
    }

    #[test]
    fn a_caller_gets_the_door_s_two_names_and_a_token_for_its_audience() {
        let rule = egress_rule();
        assert_eq!(
            rule["https"]["hostnames"],
            serde_json::json!([
                "agents.tenir-door.svc",
                "agents.tenir-door.svc.cluster.local"
            ]),
            "the actor resolves a name only when the policy lists both"
        );
        let effect = &rule["https"]["effects"]["replaceHeaders"][0];
        assert_eq!(effect["header"], "Authorization");
        assert_eq!(effect["prefix"], "Bearer ");
        assert_eq!(
            effect["actorJwt"]["audiences"],
            serde_json::json!(["https://agents.tenir-door.svc"])
        );
        assert_eq!(effect["actorJwt"]["expirationSeconds"], 900);
    }
}
