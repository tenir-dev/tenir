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
//! each team's driver.
//!
//! What a request meets, in order: the target header a caller sent is
//! dropped; the token is checked against two issuers; the team's external
//! authorisation filter asks the team's session driver who the caller is and
//! which actor serves it; the router, over mTLS with the door's pod
//! certificate, resumes the actor. The driver sees every finished request
//! through the gRPC access log.
//!
//! The session driver serves, in `tenir-runs-<team>`, the Service
//! `session-driver` on two ports, both over TLS with a certificate of the
//! `servicedns` signer: 9001 for gRPC (external authorisation and the access
//! log service), and 9002 for HTTP (`/k8s/jwks`, the API server's signing keys
//! that Envoy cannot fetch itself, because it sends no token of its own).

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
/// The port of the driver's gRPC server: external authorisation and the
/// access log service.
pub const DRIVER_GRPC_PORT: u16 = 9001;
/// The port of the driver's HTTP server, which relays the API server's keys.
pub const DRIVER_HTTP_PORT: u16 = 9002;
/// The API server's issuer, unless the pack's parameter says another.
pub const DEFAULT_ISSUER: &str = "https://kubernetes.default.svc.cluster.local";
/// How long a lifetime an actor token asks for, in seconds. Egress mints it
/// for 5 to 60 minutes and caches it.
const ACTOR_TOKEN_SECONDS: u32 = 900;

/// Where the pod mounts what the configuration reads.
const CONFIG_DIR: &str = "/etc/door";
const SERVING_DIR: &str = "/run/door/serving";
const CLIENT_DIR: &str = "/run/door/client";
const TRUST_BUNDLE: &str = "/run/door/servicedns-ca/trust-bundle.pem";

const TYPE_URL: &str = "type.googleapis.com";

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
        // Whatever target the caller sent goes first: only a session
        // driver's answer names an actor.
        json!({
            "name": "strip_target",
            "typed_config": {
                "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.header_mutation.v3.HeaderMutation"),
                "mutations": { "request_mutations": [{ "remove": "ate-target-actor" }] },
            },
        }),
        json!({
            "name": "envoy.filters.http.jwt_authn",
            "typed_config": {
                "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.jwt_authn.v3.JwtAuthentication"),
                "providers": {
                    // The API server's service account tokens, for pods. Its
                    // keys come from a session driver, since Envoy cannot
                    // fetch them.
                    "kubernetes": {
                        "issuer": issuer,
                        "audiences": [AUDIENCE],
                        "payload_in_metadata": "jwt_payload",
                        "remote_jwks": {
                            "http_uri": {
                                "uri": "https://jwks-relay/k8s/jwks",
                                "cluster": "jwks_relay",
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
                        "payload_in_metadata": "jwt_payload",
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
                "metadata_context_namespaces": ["envoy.filters.http.jwt_authn"],
                "status_on_error": { "code": "ServiceUnavailable" },
            },
        }));
    }
    filters.push(json!({
        "name": "envoy.filters.http.router",
        "typed_config": { "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.router.v3.Router") },
    }));
    // A team's driver counts the requests in flight for each actor from the
    // requests that finish: the log of a request goes to the driver of the
    // team whose path it was for.
    let access_log: Vec<Value> = teams
        .iter()
        .map(|team| {
            json!({
                "name": "envoy.access_loggers.http_grpc",
                "filter": { "header_filter": { "header": {
                    "name": "x-envoy-original-path",
                    "string_match": { "prefix": format!("/{team}/") },
                } } },
                "typed_config": {
                    "@type": format!("{TYPE_URL}/envoy.extensions.access_loggers.grpc.v3.HttpGrpcAccessLogConfig"),
                    "common_config": {
                        "log_name": format!("door-{team}"),
                        "transport_api_version": "V3",
                        "grpc_service": { "envoy_grpc": { "cluster_name": driver_cluster(team) } },
                    },
                    "additional_request_headers_to_log": ["tenir-session", "ate-target-actor"],
                },
            })
        })
        .collect();
    json!({
        "resources": [{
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
                        "normalize_path": true,
                        "rds": { "route_config_name": "door_routes", "config_source": file_source("rds.yaml") },
                        "access_log": access_log,
                        "http_filters": filters,
                    },
                }],
            }],
        }],
    })
}

/// The cluster of an upstream that Envoy calls over TLS, which the
/// `servicedns` trust bundle verifies by name. `client` has the door present
/// its pod certificate.
fn tls_cluster(
    name: &str,
    endpoints: &[(String, u16)],
    san: Value,
    sni: bool,
    client: bool,
    http2: bool,
) -> Value {
    let mut common = json!({
        "validation_context": {
            "trusted_ca": { "filename": TRUST_BUNDLE },
            "match_typed_subject_alt_names": [{ "san_type": "DNS", "matcher": san }],
        },
    });
    if client {
        common["tls_certificate_sds_secret_configs"] =
            json!([{ "name": "client", "sds_config": file_source("sds-client.yaml") }]);
    }
    let lb: Vec<Value> = endpoints
        .iter()
        .map(|(host, port)| json!({ "endpoint": { "address": { "socket_address": { "address": host, "port_value": port } } } }))
        .collect();
    let protocol = if http2 {
        json!({ "explicit_http_config": { "http2_protocol_options": {} } })
    } else {
        json!({ "explicit_http_config": { "http_protocol_options": {} } })
    };
    let mut tls = json!({
        "@type": format!("{TYPE_URL}/envoy.extensions.transport_sockets.tls.v3.UpstreamTlsContext"),
        "common_tls_context": common,
    });
    // The name that the server's certificate carries. A cluster of several
    // servers sends none, and each presents the one certificate it has.
    if let Some((host, _)) = endpoints.first().filter(|_| sni) {
        tls["sni"] = json!(host);
    }
    json!({
        "@type": format!("{TYPE_URL}/envoy.config.cluster.v3.Cluster"),
        "name": name,
        "type": "STRICT_DNS",
        "connect_timeout": "5s",
        "load_assignment": {
            "cluster_name": name,
            "endpoints": [{ "lb_endpoints": lb }],
        },
        "typed_extension_protocol_options": {
            "envoy.extensions.upstreams.http.v3.HttpProtocolOptions": {
                "@type": format!("{TYPE_URL}/envoy.extensions.upstreams.http.v3.HttpProtocolOptions"),
                "explicit_http_config": protocol["explicit_http_config"],
            },
        },
        "transport_socket": { "name": "envoy.transport_sockets.tls", "typed_config": tls },
    })
}

fn clusters(teams: &BTreeSet<&Name>, substrate: &str) -> Value {
    let exact = |host: String| json!({ "exact": host });
    let router = format!("atenet-router.{substrate}.svc");
    let idp = format!("idp.{substrate}.svc");
    let mut resources = vec![
        // Agent Substrate's router, over mTLS with the door's pod certificate.
        tls_cluster(
            "router",
            &[(router.clone(), 443)],
            exact(router),
            true,
            true,
            false,
        ),
        // Agent Substrate's issuer of actor tokens publishes its keys itself.
        tls_cluster("idp", &[(idp.clone(), 443)], exact(idp), true, false, false),
    ];
    // A team's session driver answers the door's questions and receives its
    // access log, over the same connection, with the door's certificate.
    for team in teams {
        let host = driver_host(team);
        resources.push(tls_cluster(
            &driver_cluster(team),
            &[(host.clone(), DRIVER_GRPC_PORT)],
            exact(host),
            true,
            true,
            true,
        ));
    }
    // Any team's driver relays the API server's keys: the relay is every
    // driver, one after another.
    let relays: Vec<(String, u16)> = teams
        .iter()
        .map(|team| (driver_host(team), DRIVER_HTTP_PORT))
        .collect();
    let mut relay = tls_cluster(
        "jwks_relay",
        &relays,
        json!({ "safe_regex": { "regex": format!("{DRIVER_SERVICE}\\.tenir-runs-[a-z0-9-]+\\.svc") } }),
        false,
        false,
        false,
    );
    if relays.is_empty() {
        // No driver yet: no host to name, and nothing to ask.
        relay["load_assignment"]["endpoints"] = json!([]);
    }
    resources.push(relay);
    json!({ "resources": resources })
}

fn routes(agents: &[Agent]) -> Value {
    let mut routes: Vec<Value> = agents
        .iter()
        .map(|agent| {
            let team = &agent.team;
            json!({
                "match": { "prefix": format!("/{team}/{}/", agent.name) },
                "route": {
                    "cluster": "router",
                    "prefix_rewrite": "/",
                    "timeout": format!("{}s", agent.answer_seconds),
                },
                "typed_per_filter_config": {
                    authz_filter(team): {
                        "@type": format!("{TYPE_URL}/envoy.config.route.v3.FilterConfig"),
                        "config": {
                            "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.ext_authz.v3.ExtAuthzPerRoute"),
                            "check_settings": {},
                        },
                    },
                },
            })
        })
        .collect();
    routes.push(json!({
        "match": { "prefix": "/" },
        "direct_response": { "status": 404, "body": { "inline_string": "no such agent\n" } },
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

    fn http_filters(config: &Config) -> Vec<Value> {
        resources(config, "lds.yaml")[0]["filter_chains"][0]["filters"][0]["typed_config"]
            ["http_filters"]
            .as_array()
            .unwrap()
            .clone()
    }

    #[test]
    fn a_route_for_each_agent_and_a_404_for_the_rest() {
        let config = config(&two(), "ate-system", DEFAULT_ISSUER);
        let routes = resources(&config, "rds.yaml");
        let hosts = &routes[0]["virtual_hosts"][0]["routes"];
        let prefixes: Vec<&str> = hosts
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["match"]["prefix"].as_str().unwrap())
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
        let first = &hosts[0];
        assert_eq!(first["route"]["cluster"], "router");
        assert_eq!(
            first["route"]["prefix_rewrite"], "/",
            "the door strips the prefix"
        );
        assert_eq!(first["route"]["timeout"], "60s", "the agent's answer time");
        assert_eq!(hosts[1]["route"]["timeout"], "300s");
        assert_eq!(hosts[2]["route"]["timeout"], "30s");
        let last = &hosts[3];
        assert_eq!(last["direct_response"]["status"], 404);
        assert!(last.get("route").is_none());
    }

    #[test]
    fn a_route_turns_on_its_own_team_s_filter_and_no_other() {
        let config = config(&two(), "ate-system", DEFAULT_ISSUER);
        let routes = resources(&config, "rds.yaml");
        let list = routes[0]["virtual_hosts"][0]["routes"].as_array().unwrap();
        for (route, team, other) in [
            (0, "claims", "growth"),
            (1, "growth", "claims"),
            (2, "growth", "claims"),
        ] {
            let per = &list[route]["typed_per_filter_config"];
            let own = &per[format!("ext_authz_{team}")];
            assert_eq!(
                own["@type"],
                "type.googleapis.com/envoy.config.route.v3.FilterConfig"
            );
            assert_eq!(
                own["config"]["@type"],
                "type.googleapis.com/envoy.extensions.filters.http.ext_authz.v3.ExtAuthzPerRoute"
            );
            assert_eq!(own["config"]["check_settings"], serde_json::json!({}));
            assert!(per.get(format!("ext_authz_{other}")).is_none(), "{per}");
            assert_eq!(per.as_object().unwrap().len(), 1);
        }
        assert!(list[3].get("typed_per_filter_config").is_none());
    }

    #[test]
    fn one_filter_for_each_team_and_every_one_is_off_until_a_route_asks() {
        let config = config(&two(), "ate-system", DEFAULT_ISSUER);
        let filters = http_filters(&config);
        let order: Vec<&str> = filters
            .iter()
            .map(|f| f["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            order,
            [
                "strip_target",
                "envoy.filters.http.jwt_authn",
                "ext_authz_claims",
                "ext_authz_growth",
                "envoy.filters.http.router"
            ],
            "the target is dropped first, the token is checked, the driver is asked, then the router"
        );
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
                serde_json::json!(["envoy.filters.http.jwt_authn"]),
                "the driver sees the token's claims"
            );
        }
    }

    #[test]
    fn a_caller_s_own_target_never_reaches_the_router() {
        let config = config(&two(), "ate-system", DEFAULT_ISSUER);
        let filters = http_filters(&config);
        let strip = &filters[0];
        assert_eq!(
            strip["typed_config"]["@type"],
            "type.googleapis.com/envoy.extensions.filters.http.header_mutation.v3.HeaderMutation"
        );
        assert_eq!(
            strip["typed_config"]["mutations"]["request_mutations"],
            serde_json::json!([{ "remove": "ate-target-actor" }])
        );
        // Nothing but the driver's answer may set it, so no other filter
        // writes it from a caller's header.
        let text = &config.files["lds.yaml"];
        assert_eq!(
            text.matches("ate-target-actor").count(),
            1 + 2,
            "dropped once, and logged once for each of the two teams: {text}"
        );
    }

    #[test]
    fn the_token_has_two_issuers_for_the_door_s_audience() {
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
        for provider in ["kubernetes", "actor"] {
            assert_eq!(
                providers[provider]["audiences"],
                serde_json::json!([AUDIENCE])
            );
            assert_eq!(providers[provider]["payload_in_metadata"], "jwt_payload");
        }
        assert_eq!(
            providers["actor"]["remote_jwks"]["http_uri"]["uri"],
            "https://idp.ate-system.svc/openid/v1/jwks"
        );
        assert_eq!(
            providers["actor"]["remote_jwks"]["http_uri"]["cluster"],
            "idp"
        );
        // Envoy cannot fetch the API server's keys: a driver relays them.
        assert_eq!(
            providers["kubernetes"]["remote_jwks"]["http_uri"]["cluster"],
            "jwks_relay"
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
    fn each_team_s_driver_gets_its_questions_and_its_access_log() {
        let config = config(&two(), "ate-system", DEFAULT_ISSUER);
        let listener = &resources(&config, "lds.yaml")[0];
        let manager = &listener["filter_chains"][0]["filters"][0]["typed_config"];
        let logs = manager["access_log"].as_array().unwrap();
        assert_eq!(logs.len(), 2);
        for (log, team) in logs.iter().zip(["claims", "growth"]) {
            assert_eq!(log["name"], "envoy.access_loggers.http_grpc");
            assert_eq!(
                log["typed_config"]["common_config"]["grpc_service"]["envoy_grpc"]["cluster_name"],
                format!("driver_{team}")
            );
            assert_eq!(
                log["filter"]["header_filter"]["header"]["string_match"]["prefix"],
                format!("/{team}/"),
                "a team's driver is told of its own agents' requests alone"
            );
            assert_eq!(
                log["typed_config"]["additional_request_headers_to_log"],
                serde_json::json!(["tenir-session", "ate-target-actor"])
            );
        }
        let clusters = resources(&config, "cds.yaml");
        for team in ["claims", "growth"] {
            let driver = named(&clusters, &format!("driver_{team}"));
            let endpoint = &driver["load_assignment"]["endpoints"][0]["lb_endpoints"][0]["endpoint"]
                ["address"]["socket_address"];
            assert_eq!(
                endpoint["address"],
                format!("session-driver.tenir-runs-{team}.svc")
            );
            assert_eq!(endpoint["port_value"], DRIVER_GRPC_PORT);
            let options = &driver["typed_extension_protocol_options"]["envoy.extensions.upstreams.http.v3.HttpProtocolOptions"];
            assert!(
                options["explicit_http_config"]["http2_protocol_options"].is_object(),
                "gRPC is HTTP/2"
            );
            let tls = &driver["transport_socket"]["typed_config"];
            assert_eq!(tls["sni"], format!("session-driver.tenir-runs-{team}.svc"));
            assert_eq!(
                tls["common_tls_context"]["validation_context"]["match_typed_subject_alt_names"][0]
                    ["matcher"]["exact"],
                format!("session-driver.tenir-runs-{team}.svc"),
                "the driver is who its name says"
            );
            assert_eq!(
                tls["common_tls_context"]["tls_certificate_sds_secret_configs"][0]["name"],
                "client",
                "the door shows its certificate to the driver"
            );
        }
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
        let manager =
            &resources(&config, "lds.yaml")[0]["filter_chains"][0]["filters"][0]["typed_config"];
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
                path.starts_with("/etc/door") || path.starts_with("/run/door/"),
                "{path} is not under what the pod mounts"
            );
        }
    }

    #[test]
    fn the_keys_of_the_api_server_come_from_any_team_s_driver() {
        let config = config(&two(), "ate-system", DEFAULT_ISSUER);
        let clusters = resources(&config, "cds.yaml");
        let relay = named(&clusters, "jwks_relay");
        let hosts: Vec<(String, u64)> = relay["load_assignment"]["endpoints"][0]["lb_endpoints"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                let a = &e["endpoint"]["address"]["socket_address"];
                (
                    a["address"].as_str().unwrap().to_owned(),
                    a["port_value"].as_u64().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            hosts,
            [
                ("session-driver.tenir-runs-claims.svc".to_owned(), 9002),
                ("session-driver.tenir-runs-growth.svc".to_owned(), 9002)
            ]
        );
        let tls = &relay["transport_socket"]["typed_config"];
        assert!(tls.get("sni").is_none(), "one name for several servers");
        let matcher = &tls["common_tls_context"]["validation_context"]["match_typed_subject_alt_names"]
            [0]["matcher"];
        let regex = matcher["safe_regex"]["regex"].as_str().unwrap();
        for ok in [
            "session-driver.tenir-runs-claims.svc",
            "session-driver.tenir-runs-growth.svc",
        ] {
            assert!(full_match(regex, ok), "{regex} {ok}");
        }
        for bad in [
            "session-driver.other.svc",
            "evil.session-driver.tenir-runs-x.svc",
            "session-driver.tenir-runs-x.svc.evil",
        ] {
            assert!(!full_match(regex, bad), "{regex} {bad}");
        }
    }

    /// Whether the regex matches the whole text, for the one shape the
    /// matcher uses: literal text, escaped dots and a character class.
    fn full_match(regex: &str, text: &str) -> bool {
        let (head, rest) = regex.split_once("[a-z0-9-]+").unwrap();
        let head = head.replace("\\.", ".");
        let tail = rest.replace("\\.", ".");
        text.strip_prefix(&head)
            .and_then(|t| t.strip_suffix(&tail))
            .is_some_and(|mid| {
                !mid.is_empty()
                    && mid
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            })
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
                "strip_target",
                "envoy.filters.http.jwt_authn",
                "envoy.filters.http.router"
            ]
        );
        let routes = resources(&config, "rds.yaml");
        assert_eq!(
            routes[0]["virtual_hosts"][0]["routes"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let clusters = resources(&config, "cds.yaml");
        let names: Vec<&str> = clusters
            .iter()
            .map(|c| c["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["router", "idp", "jwks_relay"]);
        assert_eq!(
            named(&clusters, "jwks_relay")["load_assignment"]["endpoints"],
            serde_json::json!([])
        );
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
