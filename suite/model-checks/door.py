# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
"""Writes the door's Envoy files: door.py <jwks file> <issuer> <version=weight>... > configmap.json

One route per class sends to the versions by weight. Each version has its own
picker, asked by ext_proc, and its own pods; when the picker does not answer,
the load balancer's fallback takes any ready pod of the version."""
import json, sys

NS = "tenir-models-support"
T = "type.googleapis.com/envoy."
jwks, issuer, weights = open(sys.argv[1]).read(), sys.argv[2], dict(a.split("=") for a in sys.argv[3:])

def picker(v):
    return {"@type": T + "extensions.filters.http.ext_proc.v3.ExtProcPerRoute", "overrides": {
        "grpc_service": {"envoy_grpc": {"cluster_name": f"{v}-picker", "authority": f"{v}-router.{NS}:9002"}, "timeout": "10s"}}}

def route(cls):
    clusters = []
    for v, w in weights.items():
        headers = [{"remove": h} for h in ("x-llm-d-inference-objective", "x-gateway-inference-objective", "x-gateway-destination-endpoint")]
        if cls:
            headers.append({"append": {"header": {"key": "x-llm-d-inference-objective", "value": f"{v}-{cls}"}, "append_action": "OVERWRITE_IF_EXISTS_OR_ADD"}})
        clusters.append({"name": f"{v}-pods", "weight": int(w), "response_headers_to_add": [{"header": {"key": "x-version", "value": v}}],
            "typed_per_filter_config": {
                "envoy.filters.http.ext_proc": picker(v),
                "envoy.filters.http.header_mutation": {"@type": T + "extensions.filters.http.header_mutation.v3.HeaderMutationPerRoute",
                                                      "mutations": {"request_mutations": headers}}}})
    match = {"prefix": "/v1/"}
    if cls:
        match["headers"] = [{"name": "tenir-class", "string_match": {"exact": cls}}]
    return {"match": match, "route": {"weighted_clusters": {"clusters": clusters}, "timeout": "0s", "idle_timeout": "300s",
        "retry_policy": {"retry_on": "connect-failure,refused-stream", "num_retries": 2,
                         "retry_host_predicate": [{"name": "envoy.retry_host_predicates.previous_hosts", "typed_config": {
                             "@type": T + "extensions.retry.host.previous_hosts.v3.PreviousHostsPredicate"}}]}}}

routes = {"version_info": "1", "resources": [{"@type": T + "config.route.v3.RouteConfiguration", "name": "models", "virtual_hosts": [
    {"name": "models", "domains": ["*"], "routes": [route(c) for c in ("chat", "documents", "batch", None)]}]}]}

def tcp(host, port):
    return {"endpoint": {"address": {"socket_address": {"address": host, "port_value": port}}}}

def picker_at(host):
    at = tcp(host, 9002)
    at["endpoint"]["health_check_config"] = {"port_value": 9003}
    return at

def clusters_of(v):
    h2 = {"envoy.extensions.upstreams.http.v3.HttpProtocolOptions": {"@type": T + "extensions.upstreams.http.v3.HttpProtocolOptions",
          "explicit_http_config": {"http2_protocol_options": {}}}}
    return [
        {"name": f"{v}-pods", "type": "STRICT_DNS", "connect_timeout": "2s", "dns_refresh_rate": "2s", "respect_dns_ttl": False,
         "load_balancing_policy": {"policies": [{"typed_extension_config": {"name": "envoy.load_balancing_policies.override_host", "typed_config": {
             "@type": T + "extensions.load_balancing_policies.override_host.v3.OverrideHost",
             "override_host_sources": [{"metadata": {"key": "envoy.lb", "path": [{"key": "x-gateway-destination-endpoint"}]}}],
             "fallback_policy": {"policies": [{"typed_extension_config": {"name": "envoy.load_balancing_policies.least_request", "typed_config": {
                 "@type": T + "extensions.load_balancing_policies.least_request.v3.LeastRequest"}}}]}}}}]},
         "load_assignment": {"cluster_name": f"{v}-pods", "endpoints": [{"lb_endpoints": [tcp(f"{v}-pods.{NS}.svc.cluster.local", 8000)]}]}},
        {"name": f"{v}-picker", "type": "STRICT_DNS", "connect_timeout": "0.5s", "dns_refresh_rate": "2s", "respect_dns_ttl": False,
         # A router that stopped answering keeps its streams open for ever,
         # and a failed health check does not close them: a ping does.
         "typed_extension_protocol_options": {k: {**o, "explicit_http_config": {"http2_protocol_options": {
             "connection_keepalive": {"interval": "1s", "timeout": "2s"}}}} for k, o in h2.items()},
         "common_lb_config": {"healthy_panic_threshold": {"value": 0}},
         "transport_socket_matches": [
             {"name": "health", "match": {"health": True}, "transport_socket": {"name": "envoy.transport_sockets.raw_buffer", "typed_config": {
                 "@type": T + "extensions.transport_sockets.raw_buffer.v3.RawBuffer"}}},
             {"name": "calls", "match": {}, "transport_socket": {"name": "envoy.transport_sockets.tls", "typed_config": {
                 "@type": T + "extensions.transport_sockets.tls.v3.UpstreamTlsContext", "common_tls_context": {}}}}],
         # 9003 says "not serving" as soon as the router starts to stop, half a
         # minute before 9002 closes; 9002 never says so.
         "health_checks": [{"timeout": "1s", "interval": "1s", "unhealthy_threshold": 1, "healthy_threshold": 1, "no_traffic_interval": "1s",
                            "grpc_health_check": {"service_name": "readiness"},
                            "transport_socket_match_criteria": {"health": True}}],
         "load_assignment": {"cluster_name": f"{v}-picker", "endpoints": [{"lb_endpoints": [picker_at(f"{v}-router.{NS}.svc.cluster.local")]}]}}]

first = next(iter(weights))
jwt = {"@type": T + "extensions.filters.http.jwt_authn.v3.JwtAuthentication", "providers": {"pods": {
    "issuer": issuer, "audiences": ["models.tenir-door.svc"], "local_jwks": {"inline_string": jwks}, "payload_in_metadata": "caller"}},
    "rules": [{"match": {"prefix": "/"}, "requires": {"provider_name": "pods"}}]}
rbac = {"@type": T + "extensions.filters.http.rbac.v3.RBAC", "rules": {"action": "ALLOW", "policies": {"callers": {
    "permissions": [{"any": True}],
    "principals": [{"metadata": {"filter": "envoy.filters.http.jwt_authn", "path": [{"key": "caller"}, {"key": "sub"}],
                                  "value": {"string_match": {"exact": "system:serviceaccount:growth:assistant"}}}}]}}}}
ext_proc = {"@type": T + "extensions.filters.http.ext_proc.v3.ExternalProcessor", "failure_mode_allow": True, "route_cache_action": "RETAIN",
    # Without this the router's choice is dropped, in silence.
    "metadata_options": {"receiving_namespaces": {"untyped": ["envoy.lb"]}},
    "grpc_service": {"envoy_grpc": {"cluster_name": f"{first}-picker"}, "timeout": "10s"}, "message_timeout": "10s",
    "processing_mode": {"request_header_mode": "SEND", "response_header_mode": "SEND", "request_body_mode": "FULL_DUPLEX_STREAMED",
                        "response_body_mode": "FULL_DUPLEX_STREAMED", "request_trailer_mode": "SEND", "response_trailer_mode": "SEND"}}
hcm = {"@type": T + "extensions.filters.network.http_connection_manager.v3.HttpConnectionManager", "stat_prefix": "models",
    "rds": {"route_config_name": "models", "config_source": {"path_config_source": {"path": "/etc/door/routes.json", "watched_directory": {"path": "/etc/door"}}}},
    "http_filters": [
        {"name": "envoy.filters.http.jwt_authn", "typed_config": jwt},
        {"name": "envoy.filters.http.rbac", "typed_config": rbac},
        {"name": "envoy.filters.http.header_mutation", "typed_config": {"@type": T + "extensions.filters.http.header_mutation.v3.HeaderMutation"}},
        {"name": "envoy.filters.http.ext_proc", "typed_config": ext_proc},
        {"name": "envoy.filters.http.router", "typed_config": {"@type": T + "extensions.filters.http.router.v3.Router"}}],
    "access_log": [{"name": "envoy.access_loggers.file", "typed_config": {"@type": T + "extensions.access_loggers.file.v3.FileAccessLog", "path": "/dev/stdout",
        "log_format": {"json_format": {"at": "%START_TIME%", "code": "%RESPONSE_CODE%", "flags": "%RESPONSE_FLAGS%", "why": "%RESPONSE_CODE_DETAILS%",
            "cluster": "%UPSTREAM_CLUSTER%", "host": "%UPSTREAM_HOST%", "picked": "%REQ(x-gateway-destination-endpoint)%", "proc": "%FILTER_STATE(envoy.filters.http.ext_proc:PLAIN)%", "ms": "%DURATION%", "in": "%BYTES_RECEIVED%"}}}}]}
bootstrap = {"node": {"id": "door", "cluster": "door"},
    "admin": {"address": {"socket_address": {"address": "0.0.0.0", "port_value": 19000}}},
    "static_resources": {"listeners": [{"name": "models", "address": {"socket_address": {"address": "0.0.0.0", "port_value": 8080}},
        "filter_chains": [{"filters": [{"name": "envoy.filters.network.http_connection_manager", "typed_config": hcm}]}]}],
        "clusters": [c for v in weights for c in clusters_of(v)]}}
print(json.dumps({"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": "door", "namespace": "tenir-door"},
                  "data": {"bootstrap.json": json.dumps(bootstrap), "routes.json": json.dumps(routes)}}))
