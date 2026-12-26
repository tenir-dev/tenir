// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The door's Envoy configuration, from the platform's placed agents.
//!
//! The door is Agent Substrate's pinned Envoy, in `tenir-door`, configured
//! from files alone: a bootstrap, listeners, clusters, routes and two secrets,
//! laid out as a ConfigMap that the pod mounts at `/etc/door`. Listeners,
//! clusters and routes are file-based resources with a watched directory, so
//! that a new agent reloads them without a restart, and a stream open across
//! the reload keeps flowing, as a check on a real cluster showed. The files are
//! what that check ran, with the stub that played the session driver replaced
//! by each team's driver, and the fixes made since.
//!
//! What a request meets, in order:
//!
//! 1. The door is the edge. Before a route is chosen, every header a caller
//!    sent that begins with `ate-`, `x-envoy-` or `tenir-door-` is dropped
//!    ([`CALLER_PREFIXES`]), and so is what a caller wrote of its own
//!    address ([`CALLER_ADDRESS`]): the router and the agent get the door's
//!    view of the caller's address alone. A header name with an underscore
//!    is refused (400), the caller's address is external, and the door makes
//!    its own request id. A path is normalised, and an escaped slash refused
//!    (400). A query parameter `access_token` is dropped ([`TOKEN_QUERY`]).
//! 2. The token is read from one place, `Authorization: Bearer <token>`, and
//!    checked against two issuers. Each issuer's claims go to the driver
//!    under a key of its own, [`POD_CLAIMS`] and [`ACTOR_CLAIMS`]. The door
//!    removes the token once it is verified.
//! 3. The team's external authorisation filter, turned on by that team's
//!    routes alone, asks the team's session driver who the caller is and
//!    which actor serves it. The route tells the driver which agent and
//!    which of its routes, in the check's context ([`ROUTE_CONTEXT`]), which
//!    is configuration: no header carries it. The driver gets no caller
//!    credential: neither `authorization`, nor `proxy-authorization`, nor
//!    `cookie` ([`KEPT_FROM_DRIVER`]). Its answer may set [`TARGET_HEADER`]
//!    and no other request header: an answer that tries is refused (500).
//! 4. The answer's `ate-target-actor` must name one actor of the route's own
//!    team, or the request is refused (403).
//! 5. The router, over mTLS with the door's pod certificate, resumes the
//!    actor. A path under `/_tenir` is never passed on, whatever the driver
//!    answered: the driver answers those calls itself. Neither the router
//!    nor the agent gets a caller's `authorization` or `proxy-authorization`
//!    ([`KEPT_FROM_UPSTREAM`]).
//!
//! No cookie passes the door, in either direction. Every
//! team's agents are served from one host, [`HOST`], so a cookie that one
//! team's agent or driver set would go, from a caller's cookie jar, to every
//! other team's agent there. A caller's `cookie` goes before a route is
//! chosen, so neither a driver nor an agent sees it, and the first filter,
//! `strip_caller_headers`, which is the last to see an answer, drops `set-cookie`
//! from every answer: an agent's, the headers a driver adds on an allowed
//! request, a driver's refusal, and the door's own refusals. An agent tells
//! a session by `Tenir-Session`, never by a cookie.
//!
//! What else a driver may set on the response is not held by the door: this
//! Envoy's external authorisation, over gRPC, checks only that the response
//! headers a driver sets are valid HTTP, and has no rule on their names. A
//! driver is meant to set `Tenir-Session-Restored` on an allowed request,
//! which the door must let through, and which it drops from the agent's own
//! answer ([`RESTORED_HEADER`]), so that only the driver can say it; and, on
//! a refusal, the
//! status and a body. It could set another response header on an answer to
//! its own team's callers, and so spoil its own team's requests. Through the
//! door it reaches no other team's agent or callers: no cookie passes.
//! Envoy 1.39's filter has a list of the response headers that an allowed
//! answer may add, `allowed_client_headers_on_success`, for an authorisation
//! service over HTTP alone; over gRPC its one rule on what a service sets,
//! `decoder_header_mutation_rules`, covers the request's headers and not the
//! response's
//! (<https://www.envoyproxy.io/docs/envoy/v1.39.5/api-v3/extensions/filters/http/ext_authz/v3/ext_authz.proto>).
//! So on a request it allows, a driver can replace the `location` of a
//! redirect that the agent itself answers, and the door cannot tell the
//! filter to stop it.
//!
//! The door does not police an agent's redirects. A
//! `location` that an agent sets on its answer reaches the caller as it was
//! set, and may name any host. A caller that follows it to another host and
//! sends its token there again hands that host a token the door accepts for
//! every agent that admits the caller. An actor cannot: egress puts its
//! token only into calls to the door. A pod that calls an agent must use a
//! client that drops `Authorization` when a redirect changes host. A driver
//! has no use for a redirect, and gets none to the caller: the connection
//! manager's mapping of local replies turns a refusal of the authorisation
//! filter (response flag `UAEX`) with a status from 300 to 399 into a 403,
//! and marks it, and a filter that runs on marked answers alone removes the
//! `location` and the mark. An agent's answer comes from upstream, is no
//! local reply, and keeps its own. CI's job `door` shows both on Envoy
//! 1.39.5: a driver's 307 reaches the caller as a 403 without `location`,
//! and an agent's 302 with it.
//!
//! The door finds the replica of a team's driver that leads.
//! The team's Service is headless, and the door's cluster for the driver
//! holds every ready replica and asks each, every second, by gRPC's health
//! protocol, whether it leads ([`tenir_record::agent::DRIVER_HEALTH_SERVICE`]).
//! Questions and the access log go to a replica that answered `SERVING`, and
//! to no other; with none, the door refuses the team's requests as when no
//! driver answers (503).
//!
//! The driver of the route's team sees every finished request that took one
//! of its routes, through the gRPC access log. Which driver gets a line is
//! decided by the team in the route's own metadata ([`ROUTE_METADATA`]),
//! which no request and no driver can change; a request refused before it
//! reaches a route is logged to no driver. A team's session driver serves
//! the Service `session-driver` in `tenir-runs-<team>` on one port,
//! [`DRIVER_PORT`], gRPC over TLS with a certificate of the `servicedns`
//! signer. The API server's signing keys, which Envoy cannot fetch itself
//! because it sends no token of its own, come from the key relay beside Envoy
//! in the door's own pod ([`KEY_RELAY`]), never from a team's driver.
//! The keeper asks the door's status listener
//! ([`STATUS_PORT`]) which routes Envoy holds and whether each issuer's keys
//! can be fetched.
//!
//! The door bounds what one caller and one team can take from the others,
//! and CI's job `door` shows each bound on Envoy 1.39.5:
//!
//! - Each team's requests reach the router on a budget of the team's own
//!   ([`team_budget`], `team_router_cluster`): a team whose agent answers
//!   slowly fills its own, its callers get the door's 503 with
//!   [`TEAM_FULL_BODY`], [`REFUSAL_HEADER`] and `retry-after`, and other
//!   teams' requests go on.
//! - A caller's HTTP/2 connection carries at most [`STREAMS_PER_CONNECTION`]
//!   requests at once. An honest client queues its requests at that number,
//!   which the door advertises; Envoy 1.39.5 ends the connection of a client
//!   that opens more without waiting.
//! - A request's headers arrive within [`REQUEST_HEADERS_WITHIN`], a TLS
//!   handshake ends within [`HANDSHAKE_WITHIN`], and a connection with no
//!   request in flight ends after [`IDLE_CONNECTION`].
//! - One pod takes at most [`MAX_CONNECTIONS`] connections from callers, and
//!   sheds new requests and connections at [`SHED_AT`] of its memory limit,
//!   while its readiness and status listeners go on answering
//!   (`overload_manager`).
//! - Envoy runs [`WORKERS`] worker threads, whatever the node's size, so
//!   that its connection pools and its memory do not grow with the node's
//!   cores.
//! - No `x-envoy-*` header reaches a caller, whoever set it ([`ENVOY_PREFIX`]).
//!
//! What they do not stop:
//!
//! - A caller that stays within them and still costs the door each
//!   request's token check and driver's question: no rate per caller, no
//!   token cache.
//! - Many callers of one team together filling that team's budget for each
//!   other.
//! - A pod with no token that reconnects in a loop. Each of its connections
//!   costs the door a TLS handshake on one of its [`WORKERS`] workers before
//!   any token is read, and those handshakes slow every team's requests on
//!   the same workers. Network policy, which says who reaches the port,
//!   bounds who can.
//! - Connections that take every connection a pod has, for every team, up to
//!   [`MAX_CONNECTIONS`]. No token is needed: any pod that reaches the door's
//!   port can open them, and each one that sends a request a minute, refused
//!   or not, never idles out. Network policy, which says who reaches the
//!   port, is what bounds who can do it; a limit by source address is not
//!   here.
//! - Memory. The cap on connections does not bound it, since one HTTP/2
//!   connection may hold far more than an idle one (`overload_manager`).
//!   Shedding at [`SHED_AT`] does, and it refuses every team alike, not the
//!   one whose callers filled the memory.
//! - A pod that sheds stays ready, so the Service keeps sending it callers
//!   that it refuses, by choice: readiness that followed memory would take a
//!   pod out under a flood that reaches every pod alike, and with both pods
//!   out the Service has no endpoint and every caller is refused, also once
//!   the memory is freed and until the kubelet's next probe.
//! - What all teams share. A team's budget is at most
//!   [`TEAM_BUDGET_CEILING`], and the sum over teams grows with their number:
//!   the router, the door's connections and its memory are shared, and a few
//!   teams at the ceiling with slow agents can push the door towards
//!   shedding, which refuses everyone. What bounds one team's budget below
//!   the ceiling is its charter ([`team_budget`]).
//! - Anything that reaches the router or an agent other than through the
//!   door.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tenir_record::Name;
use tenir_record::agent::{ANSWER_LIMIT_SECONDS, Caller, DRIVER_HEALTH_SERVICE};
use tenir_record::platform::{Parameter, Platform};

use crate::Index;

/// The door's namespace, and the Service callers use.
pub const NAMESPACE: &str = "tenir-door";
pub const SERVICE: &str = "agents";
/// The door's address, as a caller's egress rule and a certificate name it.
/// It is also the `host` the router and the agent get: Agent Substrate's
/// router routes by [`TARGET_HEADER`] alone on its port 443 and reads no
/// host there, so the caller's own is not passed on.
pub const HOST: &str = "agents.tenir-door.svc";
/// The audience of every token the door accepts.
pub const AUDIENCE: &str = "https://agents.tenir-door.svc";
/// The door's service account, whose pod certificate is its identity towards
/// the router: `spiffe://cluster.local/ns/tenir-door/sa/door`.
pub const ACCOUNT: &str = "door";
/// The door's Deployment, whose pod runs Envoy and the key relay: the one
/// workload outside the `tenir` component that runs Tenir's own image.
pub const DEPLOYMENT: &str = "door";
/// A team's session driver: the Service in the team's runs namespace.
pub const DRIVER_SERVICE: &str = "session-driver";
/// The one port of a driver: gRPC over TLS, for Envoy's
/// external authorisation and its access log service, and nothing else.
pub const DRIVER_PORT: u16 = 9001;
/// How long the door waits for a driver's answer before it refuses the
/// request (503). It bounds the whole check, a new session's included, whose
/// driver creates the session's actor before it answers: a driver that takes
/// longer than this to create one gets its caller a 503, and the caller's
/// retry finds the actor made.
pub const DRIVER_ANSWER_TIMEOUT: &str = "3s";
/// How long the door waits for a driver's answer on one route alone: a
/// candidate session's suspend, `POST …/_candidate/<version>/_tenir/suspend`,
/// which the team's scenario account sends between two steps of a
/// scenario. The driver answers it 204 only once the session's save is in
/// storage, and a save takes longer the more the session keeps (on a real
/// Agent Substrate, 0.05 to 0.26 s with a few files, 1.3 to 1.6 s with
/// 100 MB kept, 3.3 s when it cut a request in flight): past
/// [`DRIVER_ANSWER_TIMEOUT`], the door would refuse a suspend the driver
/// was still saving. The route overrides its team's filter's service with
/// the same driver and this timeout; the driver itself answers 503 with
/// `Retry-After` three seconds before it (`SUSPEND_CALL_WAIT` in the
/// session driver), and the suspend goes on. Every other route keeps
/// [`DRIVER_ANSWER_TIMEOUT`].
pub const SUSPEND_ANSWER_TIMEOUT: &str = "30s";
/// The driver's call, under [`RESERVED`], that suspends a candidate session.
pub const SUSPEND_CALL: &str = "suspend";
/// How often the door asks each replica of a team's driver whether it leads,
/// and how long it waits for the answer.
///
/// Envoy sends the next check one interval after the answer to the last one
/// arrived, or after its timeout ran out (CI's job `door`, case "a leader
/// that stops while its answer is slow"). So the door's health checker can
/// go on taking a replica as serving for one interval and two timeouts after
/// the replica last worked out `SERVING`: that answer may take up to a
/// timeout to arrive, the next check goes an interval later, and its
/// `NOT_SERVING`, or nothing, takes up to a timeout more. 1 s + 2 × 0.5 s =
/// 2 s, which is [`tenir_record::agent::DRIVER_SERVE_LEAD_MS`], the lead
/// with which a replica stops saying `SERVING` before it stops acting.
///
/// The door can use the replica a little longer than that: Envoy's main
/// thread then tells its workers, and a question already on its way still
/// arrives. The job measures that tail, and allows it 100 ms past the 2 s.
/// A question that arrives after the replica stopped acting is refused by
/// the driver itself, with 503 and `Retry-After`: it refuses
/// every question once it is not acting. So the cost of the tail is a
/// refused request at the edge of a lost lease, never two replicas acting.
///
/// A new leader is used as soon as the door has its first `SERVING`, at
/// most an interval and a timeout after it began to say so.
pub const DRIVER_HEALTH_INTERVAL: &str = "1s";
pub const DRIVER_HEALTH_TIMEOUT: &str = "0.5s";
/// How often the door pings each connection to a driver's replica, by
/// HTTP/2's PING, and how long it waits for the answer before it closes the
/// connection. A replica whose node is gone answers nothing,
/// and nothing else ends the streams the door holds on it, the access log's
/// above all, until TCP gives up, which takes about 15 minutes. Envoy pings
/// an interval after the last answer, plus up to 15 % of jitter (its
/// default), so a dead peer's connections are closed at the latest
/// 3 s × 1.15 + 2 s = 5.45 s after it last answered a ping. The access log's
/// next flush, a second later at most, opens its stream on the leader. It
/// does not end the streams of a replica that is alive and no longer leads:
/// that replica answers pings, and ends its streams itself.
pub const DRIVER_KEEPALIVE_INTERVAL: &str = "3s";
pub const DRIVER_KEEPALIVE_TIMEOUT: &str = "2s";
/// How often the door resolves a team's headless Service again, which is how
/// soon it sees a replica that became ready. A rollout keeps the new replica
/// ready this long, plus the cluster DNS's own cache and one health check,
/// before it stops an old one.
pub const DRIVER_DNS_REFRESH: &str = "2s";
/// The API server's issuer, unless the pack's parameter says another.
pub const DEFAULT_ISSUER: &str = "https://kubernetes.default.svc.cluster.local";
/// The pack's parameter for the API server's issuer, which the keeper fills
/// from the API server's discovery document.
pub const ISSUER_PARAMETER: &str = "serviceAccountIssuer";
/// The issuer of Agent Substrate's actor tokens, when Agent Substrate runs
/// in `substrate`: the door tells a pod from an actor by the issuer of its
/// token, so the API server's issuer must be another.
pub fn actor_issuer(substrate: &str) -> String {
    format!("https://idp.{substrate}.svc")
}
/// The templates that render from the issuer, through the renderer: the
/// Deployment, whose key relay is given it ([`key_relay_args`]), and the
/// ConfigMap, whose listeners trust its tokens.
pub const ISSUER_RENDERS: [&str; 2] = ["door.yaml", "config.yaml"];

/// How many requests one running session of an agent can usefully have in
/// flight at the router at once, for a team's budget ([`team_budget`]).
pub const REQUESTS_PER_SESSION: u32 = 8;
/// The least budget a team has towards the router: what a team whose agents
/// run one or two sessions at once still gets, so that a small team is not
/// starved by its own arithmetic.
pub const TEAM_BUDGET_FLOOR: u32 = 32;
/// The most budget a team has towards the router: Envoy's own default for
/// one cluster's connections, waiting requests and requests in flight
/// (<https://www.envoyproxy.io/docs/envoy/v1.39.5/api-v3/config/cluster/v3/circuit_breaker.proto>:
/// "If not specified, the default is 1024"), which the one shared `router`
/// cluster had for every team together before each team had its own.
pub const TEAM_BUDGET_CEILING: u32 = 1024;
/// What a caller gets when its team's budget towards the router is full:
/// the door's own 503, at once, with this body, [`REFUSAL_HEADER`] and
/// `retry-after` ([`RETRY_AFTER_SECONDS`]). Other teams' requests are not
/// touched: each team's budget is a cluster of its own.
pub const TEAM_FULL_BODY: &str =
    "this team's agents hold as many requests as the door lets one team hold; try again later\n";
/// The header that names the kind of a refusal the door makes itself, so
/// that a caller tells it from a driver's answer, an agent's, or Envoy's 503
/// when no replica serves, without reading the body. Its name begins with
/// [`DOOR_PREFIX`], which the door drops from every caller's request
/// ([`CALLER_PREFIXES`]), from the headers of every agent's answer
/// (`team_router_cluster`, which says why an agent's trailers do not pass)
/// and from all that a driver adds to an answer or to its refusal
/// (`mark_foreign_filter`): only the door's own refusal carries it. One
/// limit, within one team: on the door's refusal of a request that the
/// team's own driver allowed, that driver, by the headers it adds to its
/// allow, can overwrite the header's value, add a second value, remove it
/// (it adds `tenir-door-foreign`, and the door then drops every
/// [`DOOR_PREFIX`] header), and add other [`DOOR_PREFIX`] headers. No
/// caller, agent, router or other team's driver can, and no driver can put
/// the header on any other answer. CI's job `door` shows the driver's
/// forgery on the door's refusal as it reaches the caller.
pub const REFUSAL_HEADER: &str = "tenir-door-refusal";
/// The door's own answer, 404, for a path under no agent's route it holds:
/// an agent it does not serve, or not yet.
pub const NO_SUCH_AGENT_BODY: &str = "no such agent\n";
/// The door's own answer, 404, for a path under an agent's `_candidate`
/// that names no version.
pub const NO_SUCH_VERSION_BODY: &str = "no such version\n";
/// The door's own answer, 502, for a call under an agent's `_tenir/` that
/// reached a route the session driver should have answered itself.
pub const DRIVER_CALL_BODY: &str = "the session driver answers this call itself\n";
/// [`REFUSAL_HEADER`]'s value when a team's budget towards the router is
/// full.
pub const REFUSAL_TEAM_FULL: &str = "team-full";
/// [`REFUSAL_HEADER`]'s value when the door could not get the answer of the
/// route's team's session driver: no replica serves, the driver did
/// not answer within [`DRIVER_ANSWER_TIMEOUT`], or it could not be reached.
/// A driver's own answers never carry it, nor the router's, nor an agent's.
pub const REFUSAL_NO_DRIVER: &str = "no-driver";
/// The `retry-after` of the door's 503 when the driver did not answer, in
/// seconds: the driver's own for a passing condition
/// (`tenir_sessions::door::RETRY_AFTER_SECONDS`, which a test of that
/// crate holds equal), the time a handover of the lease leaves no replica
/// serving. A leader that crashed leaves up to 15 s; a slow
/// open goes on, and the retry finds it made.
pub const DRIVER_RETRY_AFTER_SECONDS: u32 = 2;
/// The sentence of the door's 503 when the driver did not answer, before
/// the request's id, which the door writes after it (`%REQ(X-REQUEST-ID)%`,
/// the id the door made itself): the same id names the request in the
/// door's access log, which the route's team's driver receives.
pub const NO_DRIVER_SENTENCE: &str =
    "this agent's session driver did not answer the door: try again later; this request's id is ";
/// The `retry-after` of the door's 503 for a full budget, in seconds: the
/// least HTTP can say (RFC 9110, 10.2.3: whole seconds). A team's request
/// in flight is an agent's answer, which takes seconds; past the budget the
/// door holds no request waiting for one to finish (`team_router_cluster`),
/// so a client that waits one second asks again once, about when an answer
/// may have freed a place, and not once more for every millisecond.
pub const RETRY_AFTER_SECONDS: u32 = 1;
/// The most requests one caller's HTTP/2 connection carries at once
/// (`max_concurrent_streams`), which the door advertises in its SETTINGS.
/// Envoy's default is 1024
/// (<https://www.envoyproxy.io/docs/envoy/v1.39.5/api-v3/config/core/v3/protocol.proto>);
/// its guide for an edge proxy says 100
/// (<https://www.envoyproxy.io/docs/envoy/v1.39.5/configuration/best_practices/edge>).
/// An honest client (Go's, gRPC's) queues its requests at this number, or
/// opens another connection, which [`MAX_CONNECTIONS`] counts. A client
/// that opens more streams without waiting loses its connection: Envoy
/// 1.39.5 ends it as a protocol error, with every stream on it, as CI's job
/// `door` shows (no stream answered and none reset; the readout
/// `downstream_cx_protocol_error` grows). An HTTP/1.1 connection carries one
/// request at a time, so an HTTP/1.1 caller is bounded by its connections
/// alone.
pub const STREAMS_PER_CONNECTION: u32 = 100;
/// HTTP/2's flow-control windows the door offers a caller: how much a
/// caller may send before the door has taken it in, for one stream and for
/// the whole connection, all its streams together. Envoy's defaults are
/// 16 MiB and 24 MiB; its guide for an edge proxy says 64 KiB and 1 MiB. The
/// stream's window is also the soft limit of what Envoy's codec buffers for
/// one stream; the connection's bounds what a caller has sent that the
/// codec holds unread, whatever the number of its streams. Its least value
/// is 65,535 (`initial_connection_window_size`: "gte: 65535"); 256 KiB lets
/// four streams fill their window at once.
pub const STREAM_WINDOW_BYTES: u32 = 64 * 1024;
pub const CONNECTION_WINDOW_BYTES: u32 = 256 * 1024;
/// The soft limit on what the door buffers for one connection, each way, a
/// caller's and the router's alike: Envoy's default is 1 MiB, its guide for
/// an edge proxy says 32 KiB
/// (<https://www.envoyproxy.io/docs/envoy/v1.39.5/api-v3/config/listener/v3/listener.proto>,
/// `per_connection_buffer_limit_bytes`).
pub const BUFFER_LIMIT_BYTES: u32 = 32 * 1024;
/// How long a caller has to send a request's headers once their first byte
/// arrived (`request_headers_timeout`, off by default in Envoy). Within the
/// cluster headers arrive in milliseconds; a caller that sends half of them
/// and stops has its connection closed after this.
pub const REQUEST_HEADERS_WITHIN: &str = "5s";
/// How long a caller's TLS handshake may take (`transport_socket_connect_timeout`,
/// none by default): a pod that opens a connection and sends nothing has it
/// closed after this.
pub const HANDSHAKE_WITHIN: &str = "5s";
/// How long a caller's connection may stay open with no request in flight
/// (`idle_timeout`, 1 hour by default in Envoy). An HTTP/2 connection is
/// drained with GOAWAY first. A caller's client should keep its own idle
/// time for a pooled connection under this, or retry a request it sent on a
/// connection the door had just closed.
pub const IDLE_CONNECTION: &str = "60s";
/// The most connections one door pod takes from callers at once, on the
/// agents' listener; the ready and status listeners are not refused at it
/// (`overload_manager`).
pub const MAX_CONNECTIONS: u32 = 2048;
/// The share of the container's memory limit at which the door stops taking
/// new requests and new connections, and before it the share at which it
/// gives freed memory back (`overload_manager`).
pub const SHED_AT: f64 = 0.95;
pub const SHRINK_AT: f64 = 0.90;
/// How many worker threads Envoy runs (`--concurrency` in the door's
/// Deployment, `packs/door/templates/door.yaml`). Envoy's default is one
/// for each of the node's hardware threads
/// (<https://www.envoyproxy.io/docs/envoy/v1.39.5/operations/cli>), and each
/// worker has its own connection pools towards the router: on a node of 64
/// cores the door's connections, and its memory, would be 64 workers' worth.
/// Every caller's TLS handshake, token check and proxied byte runs on a
/// worker, so the door runs two: one worker would make every team's
/// handshakes and requests share one core, where Envoy's default lets them
/// use any free core of the node. The number is pinned, so that the door's
/// connection pools and memory do not follow the node's cores. The pod's
/// 100m of CPU is a request, what the pod is promised, not a limit: the pod
/// has none, and its two workers may use two cores when the node has them
/// free.
///
/// Envoy counts each team's thresholds across its workers, and "since the
/// implementation is eventually consistent, races between threads may allow
/// limits to be potentially exceeded"
/// (<https://www.envoyproxy.io/docs/envoy/v1.39.5/intro/arch_overview/upstream/circuit_breaking>):
/// two requests of one team that arrive on two workers at the same instant
/// may take one place past the budget. Requests on one caller's connection
/// are on one worker, and are held to the budget exactly.
pub const WORKERS: u32 = 2;
/// How long a team's connection to the router stays open with no request on
/// it (`idle_timeout` of the cluster's `HttpProtocolOptions`, one hour by
/// default in Envoy:
/// <https://www.envoyproxy.io/docs/envoy/v1.39.5/api-v3/config/core/v3/protocol.proto>).
/// A burst that follows another within it reuses its connections; past it
/// the door holds none for a team that sends nothing.
pub const ROUTER_IDLE_CONNECTION: &str = "10s";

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
/// sets it, and only to an actor of the route's team; it is the one request
/// header a driver's answer may set.
pub const TARGET_HEADER: &str = "ate-target-actor";
/// The key, in the external authorisation's context extensions, under which
/// each route tells the driver which agent and which of its routes:
/// `<team>/<agent>` on the serving route, `<team>/<agent>/_candidate` on the
/// candidate route. It is the route's own configuration, which no request
/// and no driver can change, and no header carries it: neither the router
/// nor the agent sees it. The route's `name` is the same text, which the
/// access log's entries carry as their route name. On the candidate route
/// the version is the path's segment after `/<team>/<agent>/_candidate/`,
/// which the route holds to the shape of a name.
pub const ROUTE_CONTEXT: &str = "route";
/// The query parameter that a token may come in by default
/// (RFC 6750, 2.3). The door reads a token from `Authorization` alone, and
/// drops this parameter before anything reads the query, so that a token
/// sent there is neither a second way in nor passed on to the driver, the
/// router or the agent.
pub const TOKEN_QUERY: &str = "access_token";
/// The request headers the driver never gets: a caller's credentials. The
/// door hands the driver the claims it verified instead.
pub const KEPT_FROM_DRIVER: &[&str] = &["authorization", "proxy-authorization", "cookie"];
/// The request headers that neither the router nor the agent gets: a
/// caller's credentials for the door, and its cookies, which the door drops
/// before a route is chosen as well ([`COOKIE`]).
pub const KEPT_FROM_UPSTREAM: &[&str] = &["authorization", "proxy-authorization", "cookie"];
/// A caller's cookies, which the door drops before a route is chosen, so
/// that neither a driver nor an agent sees them.
pub const COOKIE: &str = "cookie";
/// The answer's cookies, which the door drops from every answer, an agent's,
/// a driver's and its own.
pub const SET_COOKIE: &str = "set-cookie";
/// What a caller may write of its own address, and of the door's host and
/// port as it reached them, which the door drops before a route is chosen.
/// The door is the edge: Envoy then sets `x-forwarded-for` to the address
/// the caller connected from, and the router and the agent get that alone,
/// and no `x-forwarded-host` or `x-forwarded-port`, which this Envoy adds
/// only when asked to.
pub const CALLER_ADDRESS: &[&str] = &[
    "x-forwarded-for",
    "forwarded",
    "x-real-ip",
    "x-forwarded-host",
    "x-forwarded-port",
];
/// The prefixes of the request headers a caller may never send through the
/// door: Agent Substrate's (`ate-`, the target among them), Envoy's own
/// (`x-envoy-`: a timeout, a retry, an original path) and the door's own
/// (`tenir-door-`: the route's mark and the status listener's).
pub const CALLER_PREFIXES: &[&str] = &["ate-", ENVOY_PREFIX, DOOR_PREFIX];
/// The door's own headers: the route's mark, the status listener's, and the
/// refusal's ([`REFUSAL_HEADER`]). The door drops them from a caller's
/// request, from an agent's answer's headers (`team_router_cluster`), and from what a
/// driver adds to an answer or to its refusal (`mark_foreign_filter`).
pub const DOOR_PREFIX: &str = "tenir-door-";
/// Envoy's own headers, which the door drops from a caller's request and
/// from every answer to a caller, whoever set them: Agent Substrate's router
/// is an Envoy too, and its `x-envoy-upstream-service-time` would tell a
/// caller how long the actor took, and so whether it was resumed. `server:
/// envoy` stays: it names the door's software and no version, which every
/// caller of the door knows already.
pub const ENVOY_PREFIX: &str = "x-envoy-";
/// The namespace of a route's own metadata, `{team, route}`: the team whose
/// driver gets the route's access log, and `serving` or `candidate`. It is
/// configuration, which no request and no driver can change.
pub const ROUTE_METADATA: &str = "tenir.door";
/// The path segment of the candidate route, `/<team>/<agent>/_candidate/<version>/`.
pub const CANDIDATE: &str = "_candidate";
/// Paths `/<team>/<agent>/_tenir` and under it (and a candidate's) are the
/// driver's own calls, never passed on to the agent.
pub const RESERVED: &str = "_tenir";

/// The key relay: the command `tenir key-relay`, Tenir's
/// image beside Envoy in the door's own pod, which does this and nothing
/// else:
///
/// - It listens on the pod's loopback address only, [`KEY_RELAY_PORT`], and
///   serves one path, `GET` [`KEY_RELAY_PATH`]. Anything else gets 404. It
///   proxies nothing.
/// - It fetches the API server's signing keys from `--jwks-url`, after the
///   discovery document at `--discovery-url`, with the pod's own projected
///   token, which it reads again before each fetch, because the kubelet
///   rotates it. The two URLs are of one server, the token goes to it alone,
///   and the relay verifies it with the pod's own CA.
/// - It fetches once every `--every` ([`KEY_RELAY_EVERY_SECONDS`]). It
///   serves a key set only after it has checked that the set is JSON, holds
///   at least one key, and is at most `--max-bytes` ([`KEY_RELAY_MAX_BYTES`],
///   64 KiB).
/// - While the API server cannot be reached, it serves the last good set for
///   at most `--keep` ([`KEY_RELAY_KEEP_SECONDS`], 10 minutes) after the last
///   fetch that worked. After that it answers 503, and the door refuses pod
///   tokens.
/// - It serves nothing while the issuer in the API server's discovery
///   document, `--discovery-url`, differs from `--issuer`, the one the door
///   was rendered for.
///
/// The door's Deployment runs `tenir` with these arguments, then `--issuer`
/// and the API server's issuer ([`key_relay_args`]).
///
/// **These arguments are a contract with every later release**.
/// On a Tenir release the relay's container gets the new image before
/// the door's files are rendered again, so the new command meets the
/// arguments this release wrote. A flag of the command, once released, is
/// never removed, never made stricter, and never changes its default. A
/// roll back runs the other way: the door is rendered again for the older
/// release first, since an older command refuses a flag it does not know.
/// A change here adds its command line to the test
/// `every_released_command_line_still_parses` of `tenir key-relay`, which
/// fails until it does, and keeps the lines that are there.
pub const KEY_RELAY: &[&str] = &[
    "key-relay",
    "--listen",
    "127.0.0.1:9002",
    "--path",
    "/k8s/jwks",
    "--jwks-url",
    "https://kubernetes.default.svc/openid/v1/jwks",
    "--discovery-url",
    "https://kubernetes.default.svc/.well-known/openid-configuration",
    "--every",
    "60s",
    "--keep",
    "600s",
    "--max-bytes",
    "65536",
];
/// Where the key relay serves the API server's keys, as Envoy fetches them.
pub const KEY_RELAY_PORT: u16 = 9002;
pub const KEY_RELAY_PATH: &str = "/k8s/jwks";
/// How often the key relay fetches the API server's keys.
pub const KEY_RELAY_EVERY_SECONDS: u32 = 60;
/// How long the key relay serves the last good key set after the last fetch
/// that worked: a key that was rotated out is trusted this long at most.
pub const KEY_RELAY_KEEP_SECONDS: u32 = 600;
/// The largest key set the key relay serves.
pub const KEY_RELAY_MAX_BYTES: u32 = 64 * 1024;

/// The door's readiness listener, on the pod's address and plain HTTP, which
/// the kubelet's probe calls. It answers 200 on [`READY_PATH`] from Envoy
/// itself, so a pod is ready while Envoy serves its listeners, and an issuer
/// that cannot be reached for a moment does not take the door away while its
/// cached keys still verify tokens. No Service names it, and it reaches no
/// upstream.
pub const READY_PORT: u16 = 8081;
pub const READY_PATH: &str = "/ready";

/// The door's status listener, for the keeper alone: the
/// Service [`STATUS_SERVICE`], which the network policy admits from the
/// keeper's namespace and nobody else. It serves its own routes, in the
/// routes file, and nothing else:
///
/// - `GET /routes/<version>` answers 200 only when this pod's Envoy holds
///   the routes of `<version>`, the version of the three files a request
///   depends on, [`Config::routes_version`], and the status listener and one
///   cluster of the same version:
///   - the listeners: the status listener writes the version into its
///     header `tenir-door-status` on each of its requests;
///   - the routes: the route for `/routes/<version>` takes a request only
///     when that header holds the same version;
///   - the clusters: that route goes to the cluster `routes-<version>`,
///     which reaches this pod's readiness listener.
///
///   A pod that kept an older listener file answers 404, one that kept older
///   routes 404, and one that kept older clusters 503 (no such cluster); a
///   pod that restarted on a file Envoy refused has none of it.
/// - `GET` [`STATUS_LOADED`], and that exact path alone, with no query,
///   answers the version of the last listeners file and of the last
///   clusters file that Envoy applied whole: Envoy's readouts
///   `listener_manager.lds.version_text` and
///   `cluster_manager.cds.version_text`, from its admin interface
///   ([`ADMIN_SOCKET`]), through a route whose path is fixed, so that the
///   status listener reads nothing else there. Each file carries its version
///   as its `version_info`, and Envoy sets a readout only when it applied
///   every resource of the file. It applies listeners and clusters one at a
///   time, and keeps the rest of a file when it refuses one: a refused
///   `door` listener, or a refused driver's cluster, leaves `/routes/` on the
///   new version and this readout on the one before (CI's job `door`).
///
///   The keeper asks every pod behind [`STATUS_SERVICE`] both (the check
///   `routesHeld`), and a pod holds the version only when it answers 200 on
///   `/routes/<version>` and both readouts are the version.
///
///   A known gap: a listener that Envoy accepted, and then could not start
///   on a worker thread, is removed again
///   (`listener_manager.listener_create_failure`) while the listeners
///   readout stays on its version. Neither answer shows it.
/// - `GET /keys/pod` and `GET /keys/actor` fetch each issuer's keys now,
///   through the clusters the token filter fetches them through.
pub const STATUS_PORT: u16 = 8090;
pub const STATUS_SERVICE: &str = "door-status";
/// The status listener's paths.
pub const STATUS_ROUTES: &str = "/routes/";
pub const STATUS_POD_KEYS: &str = "/keys/pod";
pub const STATUS_ACTOR_KEYS: &str = "/keys/actor";
/// The status listener's path for the versions of the listeners and the
/// clusters that Envoy applied whole ([`STATUS_PORT`]).
pub const STATUS_LOADED: &str = "/loaded";
/// The readouts, in the answer on [`STATUS_LOADED`], of the version of the
/// last listeners file and the last clusters file that Envoy applied whole,
/// as `<readout>: "<version>"`, one a line.
pub const LISTENERS_READOUT: &str = "listener_manager.lds.version_text";
pub const CLUSTERS_READOUT: &str = "cluster_manager.cds.version_text";
/// What the route for [`STATUS_LOADED`] asks Envoy's admin interface: its
/// statistics whose names match `ds.version_text`, which are the two
/// readouts alone (CI's job `door` reads the answer whole).
pub(super) const LOADED_ADMIN_PATH: &str = "/stats?filter=ds.version_text";
/// The cluster that reaches Envoy's own admin interface, for
/// [`STATUS_LOADED`] alone.
pub(super) const ADMIN_CLUSTER: &str = "admin";
/// The header the status listener alone sets on its requests, before a
/// route is chosen, to the version of its listener file: it picks the status
/// routes. The door's own listener drops it, with every `tenir-door-`
/// header, before a route is chosen.
pub(super) const STATUS_HEADER: &str = "tenir-door-status";
/// The ConfigMap key that holds the version of the rendered files a request
/// depends on (listeners, clusters and routes), which the keeper's check
/// `routes` reads from the cluster and asks every door pod for.
pub const ROUTES_VERSION_KEY: &str = "routes-version";

/// Envoy's admin interface: a Unix socket in a volume that only Envoy's
/// container mounts, so that the key relay, which shares the pod's loopback
/// address, cannot reach it. Two fixed paths of it are reachable on the
/// loopback address, for the pod's stop alone ([`STOP_PORT`]).
pub const ADMIN_SOCKET: &str = "/run/door/admin/admin.sock";

/// The door's stop listener, on the pod's loopback address alone:
/// what the `envoy` container's pre-stop ([`stop_command`]) asks Envoy, and
/// nothing else. `POST` [`STOP_DRAIN_PATH`] starts Envoy's graceful drain of
/// the agents' listener (the admin interface's
/// `/drain_listeners?graceful&inboundonly`: the agents' listener is the one
/// marked `INBOUND`), and `GET` [`STOP_ACTIVE_PATH`] answers Envoy's count
/// of the agents' requests in flight (`http.door.downstream_rq_active`).
/// No Service names it and it is not on the pod's address: only the pod's
/// own containers reach it, Envoy's and the key relay's.
pub const STOP_PORT: u16 = 8082;
pub const STOP_DRAIN_PATH: &str = "/drain";
pub const STOP_ACTIVE_PATH: &str = "/active";
/// What the stop listener's routes ask the admin interface.
const DRAIN_ADMIN_PATH: &str = "/drain_listeners?graceful&inboundonly";
const ACTIVE_ADMIN_PATH: &str = "/stats?filter=http.door.downstream_rq_active";
/// Envoy's count of the agents' requests in flight, as the admin interface
/// writes it, `<readout>: <count>`.
pub const ACTIVE_READOUT: &str = "http.door.downstream_rq_active";
/// How long a stopping door pod waits at least, after its drain began,
/// before Envoy gets SIGTERM: the time the Service's endpoints and
/// every node's proxy take to stop sending it new connections, as the
/// 10-second sleep before it did.
pub const STOP_LEAST_SECONDS: u64 = 10;
/// How long a stopping door pod waits at most: the least wait, the
/// longest answer time an agent may have
/// ([`tenir_record::agent::ANSWER_LIMIT_SECONDS`], 5 minutes) and 5 seconds
/// for the answer to be sent. A request that reached the pod within the
/// least wait and is answered within its agent's `answerWithin` finishes; a
/// request still in flight after this is cut when Envoy gets SIGTERM.
pub const STOP_MOST_SECONDS: u64 =
    STOP_LEAST_SECONDS + tenir_record::agent::ANSWER_LIMIT_SECONDS + 5;
/// The door pod's `terminationGracePeriodSeconds`: the longest pre-stop and
/// 15 seconds for Envoy to exit on SIGTERM and the key relay, a sidecar that
/// the kubelet stops after Envoy, to exit after it.
pub const STOP_GRACE_SECONDS: u64 = STOP_MOST_SECONDS + 15;
/// How long the pod's stop waits at most for one answer of the stop
/// listener ([`stop_command`]): a listener that takes the connection and
/// never answers costs this, and not the pod's grace period.
pub const STOP_ASK_SECONDS: u64 = 5;
const _: () = assert!(
    STOP_LEAST_SECONDS + STOP_ASK_SECONDS + 1 < STOP_MOST_SECONDS
        && STOP_MOST_SECONDS + 2 < STOP_GRACE_SECONDS
);

/// The `envoy` container's pre-stop, a command the kubelet runs in
/// that container when the pod is deleted, before Envoy gets SIGTERM: Envoy
/// has no drain of its own on SIGTERM, and exits at once with every request
/// in flight. The image is Ubuntu's, with `bash` and no HTTP client, so the
/// command speaks HTTP/1.1 to the stop listener ([`STOP_PORT`]) through
/// bash's own `/dev/tcp`. In order:
///
/// 1. It starts Envoy's drain of the agents' listener (`--drain-strategy
///    immediate`, the Deployment's command): from then on every answer on
///    an HTTP/1.1 connection carries `connection: close`, every HTTP/2
///    connection gets GOAWAY, and a connection is closed once its requests
///    end, so callers move to the other pod. Envoy goes on taking requests
///    and new connections, and answers each.
/// 2. It waits [`STOP_LEAST_SECONDS`].
/// 3. It waits, reading Envoy's count once a second, until no agent's
///    request is in flight, and ends there, or at [`STOP_MOST_SECONDS`]
///    after it began. Envoy then gets SIGTERM and exits, and a request still
///    in flight is cut: an HTTP/1.1 caller sees its connection closed
///    without the answer, an HTTP/2 caller its stream reset.
///
/// When the drain cannot be started, because the stop listener refuses the
/// connection, answers anything but 200, or takes the connection and never
/// answers (an older listeners file, after a roll back, or one Envoy
/// refused), it does what the pod did before the drain: it waits
/// [`STOP_LEAST_SECONDS`] and ends, with no drain. Each read of the stop
/// listener waits [`STOP_ASK_SECONDS`] at most, and none goes past
/// [`STOP_MOST_SECONDS`], so the command ends within
/// [`STOP_LEAST_SECONDS`] and [`STOP_ASK_SECONDS`] when it cannot drain,
/// and within [`STOP_MOST_SECONDS`] and 2 seconds in every case, under the
/// pod's grace period ([`STOP_GRACE_SECONDS`]).
///
/// So a pod with no request in flight stops in about
/// [`STOP_LEAST_SECONDS`], and one with a long answer under way waits for
/// it. CI's job `door` runs this command in the real Envoy's container, and
/// against a stop listener that refuses, answers 404, and never answers.
pub fn stop_command() -> Vec<String> {
    stop_command_within(STOP_MOST_SECONDS)
}

/// The same, for a door that waits up to `most` seconds.
pub(super) fn stop_command_within(most: u64) -> Vec<String> {
    let script = format!(
        r#"# The door's stop: Envoy drains, and the pod waits for the requests in flight.
# ask METHOD PATH: the stop listener's status and, when it gave one, Envoy's count;
# each read waits {ask} s at most, and none goes past {most} s.
ask() {{
  local line code="" value="" rc left until=$((SECONDS + {ask}))
  [ "$until" -le {most} ] || until={most}
  exec 3<>/dev/tcp/127.0.0.1/{port} || return 1
  printf '%s %s HTTP/1.1\r\nhost: stop\r\nconnection: close\r\ncontent-length: 0\r\n\r\n' "$1" "$2" >&3
  while left=$((until - SECONDS)); [ "$left" -gt 0 ]; do
    rc=0
    IFS= read -r -t "$left" line <&3 || rc=$?
    [ "$rc" -gt 128 ] && break
    [ "$rc" -ne 0 ] && [ -z "$line" ] && break
    line=${{line%$'\r'}}
    case "$line" in
      "HTTP/1."[01]" "*) [ -n "$code" ] || {{ code=${{line#* }}; code=${{code%% *}}; }} ;;
      {readout}:*) value=${{line##*: }} ;;
    esac
    [ "$rc" -ne 0 ] && break
  done
  exec 3<&-
  echo "${{code}}${{value:+ $value}}"
}}
# No drain, as when the stop listener refuses, answers anything but 200 or
# never answers: wait as the pod did before the drain, and end.
case "$(ask POST {drain})" in
  200 | "200 "*) ;;
  *) sleep {least}; exit 0 ;;
esac
sleep {least}
while [ "$SECONDS" -lt {most} ]; do
  [ "$(ask GET {active})" = "200 0" ] && exit 0
  sleep 1
done
"#,
        port = STOP_PORT,
        readout = ACTIVE_READOUT,
        drain = STOP_DRAIN_PATH,
        active = STOP_ACTIVE_PATH,
        least = STOP_LEAST_SECONDS,
        ask = STOP_ASK_SECONDS,
    );
    vec!["/bin/bash".to_owned(), "-c".to_owned(), script]
}

/// How long a lifetime an actor token asks for, in seconds. Egress mints it
/// for 5 to 60 minutes and caches it. The session driver refuses an actor's
/// token that lives longer: both read the one constant
/// ([`tenir_record::actor::ACTOR_TOKEN_SECONDS`]).
pub const ACTOR_TOKEN_SECONDS: u32 = tenir_record::actor::ACTOR_TOKEN_SECONDS;

/// The shape of a name ([`Name`]) and of an actor's name, as a regular
/// expression, without its length: a bounded repetition such as `{0,61}`
/// makes RE2's program larger than Envoy allows (as CI's job `door`
/// showed), and the driver, which knows the versions, and the router, which
/// knows the actors, refuse a name that is too long.
const NAME_PATTERN: &str = "[a-z0-9]([a-z0-9-]*[a-z0-9])?";
/// The largest RE2 program Envoy accepts in the door's regular expressions.
/// Envoy's default, 100, refuses a route of an agent whose team's and
/// agent's names are long; the longest names, 63 and 40 characters, make
/// patterns of about 250 characters.
const REGEX_PROGRAM_SIZE: u32 = 1000;

/// The filters of the listener, by the names the routes use.
const STRIP_FILTER: &str = "strip_caller_headers";
/// The filter that notes, for the access log, whether an answer carried
/// Agent Substrate's router's `x-envoy-upstream-service-time`, before the
/// first filter drops it from the answer.
const ANSWER_METADATA_FILTER: &str = "note_router_answer";
/// The dynamic metadata's namespace the door notes an answer's facts in,
/// which each team's driver gets in its access log: `upstream_service_time`,
/// the router's `x-envoy-upstream-service-time` (a number of milliseconds),
/// when the answer carried one. Agent Substrate's router, an Envoy, puts it
/// on an actor's answer it passes on, and not on a reply of its own, such as
/// its `503 … connection termination`; the door keeps it from callers
/// ([`ENVOY_PREFIX`]). A number, and no part of a request or of a body.
pub const ANSWER_METADATA: &str = "tenir.door.answer";
const DROP_FOREIGN_FILTER: &str = "drop_foreign_door_headers";
/// The filter that marks, on a candidate route alone, an answer that
/// carried Agent Substrate's router's `x-envoy-upstream-service-time`
/// ([`AGENT_ANSWER_HEADER`]). Off on every other route.
const MARK_AGENT_FILTER: &str = "mark_agent_answer";
/// The header the door adds, on a candidate route alone, to an answer an
/// agent's own process sent: one that carried Agent Substrate's router's
/// `x-envoy-upstream-service-time`, which the router adds to every answer an
/// actor sends, after the actor sent it, and to none of its own replies.
/// Its value is the router's own `x-envoy-upstream-service-time`, in
/// milliseconds: its presence is what counts. Envoy adds no header whose
/// value comes out empty, so an answer that carried no such time gets no
/// mark. Its name begins with [`DOOR_PREFIX`], which the door
/// drops from every agent's and driver's answer before it adds this, so no
/// agent or driver can write it. A driver can cause it: the mark is worked
/// out after a driver's headers are on the answer, so a driver that put the
/// router's `x-envoy-upstream-service-time` on its refusal, or on the
/// router's own reply through its allow, has that answer marked. A team's
/// driver already names the actor that answers, so this gives it nothing
/// new, and Tenir's driver sets no such header; the trial reads the door's
/// own refusal header before the mark. A trial's Job reads an answer as the
/// agent's own by it alone. The serving routes do not carry it: what a
/// caller of an agent reads is as it was.
pub const AGENT_ANSWER_HEADER: &str = "tenir-door-agent";
const MARK_FOREIGN_FILTER: &str = "mark_foreign_answers";
/// The filter of each team's cluster towards the router that drops every
/// [`DOOR_PREFIX`] header and [`RESTORED_HEADER`] from the agent's answer.
const AGENT_STRIP_FILTER: &str = "strip_agent_door_headers";
/// The header a session driver adds to the answers of a session it
/// restored, until the session is saved again. The
/// door drops it from the agent's own answer, so a caller reads it from the
/// driver alone: an agent cannot say it was restored.
pub const RESTORED_HEADER: &str = "tenir-session-restored";
/// The mark of every answer that is not the door's own refusal, for a full
/// budget or without the driver ([`mark_foreign_filter`]);
/// [`drop_foreign_filter`] removes it.
const FOREIGN_MARK: &str = "tenir-door-foreign";
const DROP_LOCATION_FILTER: &str = "drop_driver_location";
const TEAM_FILTER: &str = "hold_to_team";
/// The header that marks a driver's redirect the door made a refusal, for
/// the filter that removes its `location`; the filter removes it too.
const DRIVER_REDIRECT_MARK: &str = "tenir-door-driver-redirect";

/// Where the pod mounts what the configuration reads.
pub(super) const CONFIG_DIR: &str = "/etc/door";
pub(super) const SERVING_DIR: &str = "/run/door/serving";
const CLIENT_DIR: &str = "/run/door/client";
pub(super) const TRUST_BUNDLE: &str = "/run/door/servicedns-ca/trust-bundle.pem";

pub(super) const TYPE_URL: &str = "type.googleapis.com";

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

/// Tenir's own image on this platform, which the keeper's own Deployment
/// runs: the `tenir` component's `image`, or this release's image by its tag
/// when the component names none. Without a `tenir` component in the record,
/// it is the image of the release whose packs render. A Tenir release moves
/// the `tenir` component, so whatever runs this image moves with it.
pub fn tenir_image(platform: &Platform, packs: &Index) -> String {
    let release = |version: &str| {
        format!(
            "ghcr.io/tenir-dev/tenir:{}",
            version.strip_prefix('v').unwrap_or(version)
        )
    };
    match platform
        .components
        .iter()
        .find(|c| c.pack.as_str() == "tenir")
    {
        Some(component) => match component.parameters.get("image") {
            Some(Parameter::Text(image)) if !image.is_empty() => image.clone(),
            _ => release(&component.version),
        },
        None => packs
            .get("tenir")
            .map(|pack| release(pack.pin.version()))
            .unwrap_or_else(|| release(env!("CARGO_PKG_VERSION"))),
    }
}

/// An accepted agent, as far as the door cares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agent {
    pub team: Name,
    pub name: Name,
    /// How long one answer may take, which the route's timeout is.
    pub answer_seconds: u64,
    pub callers: Vec<Caller>,
    /// How many of its sessions may run at once (`atOnce`), and how many may
    /// exist (`sessions.max`): together they bound its team's budget towards
    /// the router ([`team_budget`]).
    pub at_once: u32,
    pub sessions_max: u32,
}

/// The placed agents of the platform, by team and name, as their placement
/// entries hold them. A route is rendered from the entry and
/// never from the workload's file as it stands, so an owner's change to an
/// agent's callers or answer time reaches the door when Tenir places the
/// agent again, as the rest of the agent does.
pub fn agents(platform: &Platform) -> Vec<Agent> {
    let mut agents: Vec<Agent> = platform
        .agents
        .iter()
        .map(|placed| Agent {
            team: placed.workload.team.clone(),
            name: placed.workload.name.clone(),
            answer_seconds: placed
                .serve
                .answer_within
                .as_ref()
                .map_or(ANSWER_LIMIT_SECONDS, |d| {
                    d.seconds().min(ANSWER_LIMIT_SECONDS)
                }),
            callers: placed.serve.callers.clone(),
            at_once: placed.allocation.at_once,
            sessions_max: placed.serve.sessions_max(),
        })
        .collect();
    agents.sort_by(|a, b| (&a.team, &a.name).cmp(&(&b.team, &b.name)));
    agents
}

/// A pack's parameter as the platform's component sets it, or the pack's own
/// default.
pub(super) fn parameter(
    platform: &Platform,
    packs: &Index,
    pack: &str,
    name: &str,
) -> Option<String> {
    let default = || {
        packs
            .get(pack)?
            .parameters
            .iter()
            .find(|p| p.name == name)?
            .default
            .clone()
    };
    let Some(component) = platform.components.iter().find(|c| c.pack.as_str() == pack) else {
        return default();
    };
    match component.parameters.get(name) {
        Some(Parameter::Text(text)) => Some(text.clone()),
        _ => default(),
    }
}

/// The door's files for the platform's placed agents. The
/// namespace of Agent Substrate, where the router and the issuer of actor
/// tokens are, the keeper's namespace, and the issuer of the API server's
/// tokens come from the platform's components, and from the packs' defaults
/// where a component names none. Without a door component the config is
/// empty, and no template reads it.
pub(super) fn config_of(platform: &Platform, packs: &Index) -> Config {
    let parameter = |pack: &str, name: &str| parameter(platform, packs, pack, name);
    if !platform
        .components
        .iter()
        .any(|c| c.pack.as_str() == "door")
    {
        return Config::default();
    }
    let substrate =
        parameter("agent-substrate", "namespace").unwrap_or_else(|| "ate-system".into());
    let issuer = parameter("door", ISSUER_PARAMETER).unwrap_or_else(|| DEFAULT_ISSUER.into());
    let keeper = parameter("tenir", "namespace").unwrap_or_else(|| "tenir-system".into());
    let mut config = config(&agents(platform), &substrate, &issuer);
    config.keeper = keeper;
    config.relay_image = tenir_image(platform, packs);
    config
}

/// The version of the routes that `platform` renders, which the door's
/// ConfigMap holds under [`ROUTES_VERSION_KEY`] once it is applied: what
/// every door pod holds when it serves the record's placed agents. Empty
/// without a door. The keeper waits for it before it calls an agent placed.
pub fn routes_version(platform: &Platform, packs: &Index) -> String {
    config_of(platform, packs).routes_version
}

/// What the door's pack renders its objects from.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Config {
    /// The files of the ConfigMap the pod mounts at `/etc/door`, by name,
    /// and the version of the routes under [`ROUTES_VERSION_KEY`].
    pub files: BTreeMap<String, String>,
    /// The namespaces whose pods may reach the door: the teams' runs
    /// namespaces, the namespace of Agent Substrate's egress gateway, where
    /// every task's and agent's call comes from, and the namespaces of the
    /// pods that agents name as callers.
    pub callers: Vec<String>,
    /// The arguments of the key relay's container ([`key_relay_args`]).
    pub relay: Vec<String>,
    /// The key relay's image: Tenir's own, as the keeper runs it
    /// ([`tenir_image`]).
    pub relay_image: String,
    /// The keeper's namespace, the only one that may reach the status
    /// listener.
    pub keeper: String,
    /// The version of the routes, which the status listener answers to.
    pub routes_version: String,
}

/// The SHA-256 of files, each with its name.
pub(super) fn digest(files: &[(&str, String)]) -> String {
    files
        .iter()
        .fold(Sha256::new(), |hash, (name, text)| {
            hash.chain_update(name.as_bytes())
                .chain_update([0])
                .chain_update(text.as_bytes())
                .chain_update([0])
        })
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The door's files for these agents. `substrate` is the namespace of Agent
/// Substrate, where the router and the issuer of actor tokens are, and
/// `issuer` the API server's issuer of service account tokens.
pub fn config(agents: &[Agent], substrate: &str, issuer: &str) -> Config {
    let teams: BTreeSet<&Name> = agents.iter().map(|a| &a.team).collect();
    let budgets: BTreeMap<&Name, u32> = teams
        .iter()
        .map(|team| {
            (
                *team,
                team_budget(agents.iter().filter(|a| &a.team == *team)),
            )
        })
        .collect();
    // The three files a request depends on, each with its mark of
    // `version` ([`STATUS_PORT`]).
    let render = |version: &str| {
        [
            (
                "lds.yaml",
                yaml(&listeners(&teams, issuer, substrate, version)),
            ),
            ("cds.yaml", yaml(&clusters(&budgets, substrate, version))),
            ("rds.yaml", yaml(&routes(agents, substrate, version))),
        ]
    };
    // The version is the SHA-256 of the three as rendered with an empty
    // mark: any change of a listener, a cluster or a route changes it.
    let routes_version = digest(&render(""));
    let mut files = BTreeMap::new();
    files.insert("bootstrap.yaml".to_owned(), yaml(&bootstrap()));
    for (name, text) in render(&routes_version) {
        files.insert(name.to_owned(), text);
    }
    files.insert(ROUTES_VERSION_KEY.to_owned(), format!("{routes_version}\n"));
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
        relay_image: String::new(),
        keeper: "tenir-system".to_owned(),
        routes_version,
    }
}

/// How a door reads the tokens that Agent Substrate in `substrate` signs for
/// its actors: those for `audience`, with their claims left under `claims`.
pub(super) fn actor_provider(substrate: &str, audience: &str, claims: &str) -> Value {
    json!({
        "issuer": actor_issuer(substrate),
        "audiences": [audience],
        "from_headers": bearer(),
        "forward": false,
        "payload_in_metadata": claims,
        "remote_jwks": {
            "http_uri": {
                "uri": format!("https://idp.{substrate}.svc/openid/v1/jwks"),
                "cluster": "idp",
                "timeout": "5s",
            },
            "cache_duration": "300s",
        },
    })
}

/// The rule that a caller's egress policy holds for the door, in Agent
/// Substrate's own form: the egress gateway puts a token for the calling
/// actor in place of the placeholder in `Authorization`. It names the door's
/// short name and its full name, because the actor's name resolution asks
/// for both and the actor calls the short one, as seen on a cluster.
pub fn egress_rule() -> Value {
    egress_rule_to(HOST, AUDIENCE)
}

/// That rule for the door called `host`, whose tokens are for `audience`.
pub(super) fn egress_rule_to(host: &str, audience: &str) -> Value {
    json!({
        "https": {
            "hostnames": [host, format!("{host}.cluster.local")],
            "effects": {
                "replaceHeaders": [{
                    "header": "Authorization",
                    "prefix": "Bearer ",
                    "actorJwt": {
                        "audiences": [audience],
                        "expirationSeconds": ACTOR_TOKEN_SECONDS,
                    },
                }],
            },
        },
    })
}

/// Whether `host` is one of the names the door's rule lists. A workload
/// that reaches agents gets that rule, so its hosts' rule leaves these names
/// out: Agent Substrate refuses a policy with two rules for one name on
/// one port, and the session or run would never be made.
pub fn is_door_name(host: &str) -> bool {
    tenir_record::agent::egress::lookup_names(HOST)
        .iter()
        .any(|name| name == host)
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
pub(super) fn literal(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if !(c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '/') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// A word of a path as a regular expression that also matches it in either
/// case and with any of its characters percent-encoded, so that a spelling
/// Envoy's normalisation leaves as it is still matches: `_tenir` matches
/// `%5Ftenir`, `_%74enir` and `_TENIR`. The word holds ASCII letters and `_`.
fn any_spelling(word: &str) -> String {
    word.chars()
        .map(|c| {
            let lower = c.to_ascii_lowercase();
            let upper = c.to_ascii_uppercase();
            let encoded = |c: char| format!("{:02X}", u32::from(c));
            let (l, u) = (encoded(lower), encoded(upper));
            let hex = |text: &str| -> String {
                text.chars()
                    .map(|h| {
                        if h.is_ascii_alphabetic() {
                            format!("[{}{}]", h.to_ascii_uppercase(), h.to_ascii_lowercase())
                        } else {
                            h.to_string()
                        }
                    })
                    .collect()
            };
            if lower == upper {
                format!("({}|%{})", literal(&c.to_string()), hex(&l))
            } else {
                // The two codes differ in their first digit alone: 0x74 and
                // 0x54 for `t`.
                let (first, second) = (&l[..1], &l[1..]);
                let other = &u[..1];
                format!("([{lower}{upper}]|%[{first}{other}]{})", hex(second))
            }
        })
        .collect()
}

fn file_source(file: &str) -> Value {
    file_in(CONFIG_DIR, file)
}

/// A file of a mounted ConfigMap, which Envoy reads again when the kubelet
/// writes it anew.
pub(super) fn file_in(dir: &str, file: &str) -> Value {
    json!({
        "resource_api_version": "V3",
        "path_config_source": { "path": format!("{dir}/{file}"), "watched_directory": { "path": dir } },
    })
}

/// Envoy's admin interface: a Unix socket that only Envoy's container
/// mounts, not a port on the loopback the key relay shares. The status
/// listener's `/loaded` reads it, so it is not refused at the cap of
/// connections either.
pub(super) fn admin() -> Value {
    json!({
        "address": { "pipe": { "path": ADMIN_SOCKET, "mode": 0o600 } },
        "ignore_global_conn_limit": true,
    })
}

/// The runtime of the door's Envoy: the size its regular expressions may have.
pub(super) fn layered_runtime() -> Value {
    json!({ "layers": [{
        "name": "static",
        "static_layer": {
            "re2.max_program_size.error_level": REGEX_PROGRAM_SIZE,
            "re2.max_program_size.warn_level": REGEX_PROGRAM_SIZE,
        },
    }] })
}

fn bootstrap() -> Value {
    json!({
        "node": { "id": ACCOUNT, "cluster": NAMESPACE },
        "admin": admin(),
        "layered_runtime": layered_runtime(),
        "dynamic_resources": {
            "lds_config": file_source("lds.yaml"),
            "cds_config": file_source("cds.yaml"),
        },
        "overload_manager": overload_manager(),
    })
}

/// The door's bound on connections, and how it sheds before the kubelet
/// kills it, in Envoy's overload manager
/// (<https://www.envoyproxy.io/docs/envoy/v1.39.5/configuration/operations/overload_manager/overload_manager>):
///
/// - **Connections.** The monitor `global_downstream_max_connections` refuses
///   a caller's connection past [`MAX_CONNECTIONS`] on the agents' listener:
///   Envoy closes it as soon as it accepts it. The ready and status
///   listeners, and the admin socket, opt out (`ignore_global_conn_limit`):
///   their connections count, and are never refused, so the kubelet's probe
///   and the keeper's checks are answered at the cap. Requests on the
///   connections the door holds go on. Envoy's documentation: "Listeners can
///   opt out of this global connection limit by setting
///   Listener.ignore_global_conn_limit to true ... Note that connections to
///   listeners that opt out are still tracked and count towards the global
///   limit."
/// - **Memory.** The monitor `cgroup_memory` reads the container's own
///   memory and limit from its cgroup, which is what the kubelet kills it
///   by, and Envoy 1.39 has it: "reports memory pressure as a ratio of
///   current memory usage to the memory limit". At [`SHRINK_AT`] Envoy gives
///   freed memory back to the system (`shrink_heap`); at [`SHED_AT`] it
///   answers a new request with its own 503 (`stop_accepting_requests`) and
///   closes a new connection (`tcp_listener_accept`). The ready and status
///   listeners bypass both (`bypass_overload_manager`). The heap monitor,
///   `fixed_heap`, was not taken: it counts Envoy's heap alone against a
///   number the render would have to guess, while the cgroup's figure is the
///   one that ends the pod.
///
/// What bounds memory is the shedding, not the cap on connections. The
/// pod's limit is 512 MiB. An idle caller's connection costs Envoy its TLS
/// session and connection state: CI's job `door` measures it on Envoy
/// 1.39.5 under the pod's limit, with two workers (run 48856501895): 2,047
/// idle TLS connections grew Envoy's heap by 25.5 MB, about 12.5 KB each,
/// and the container's memory from 30 MiB to 57 MiB, 11 % of the limit,
/// about 13.6 KB each. A busy
/// HTTP/2 connection may hold far more. What a caller has sent that Envoy's
/// codec holds unread, over all of the connection's streams, is bounded by
/// the connection's window, [`CONNECTION_WINDOW_BYTES`], whatever each
/// stream's window ([`STREAM_WINDOW_BYTES`]); what the codec has passed on
/// is held by each of up to [`STREAMS_PER_CONNECTION`] streams, up to
/// [`BUFFER_LIMIT_BYTES`] each in the connection manager, a soft limit that
/// stops reading once passed, not a cap. That is about 100 × 32 KiB +
/// 256 KiB, some 3.4 MiB, for one caller's connection, and 2,048 such
/// connections, some 7 GiB, would take far more than the limit. So past
/// what memory holds, the memory monitor sheds at [`SHED_AT`] before the kubelet kills
/// the pod at 100 %, and the shedding refuses every team's new requests and
/// connections alike, whichever team's callers filled the memory. A
/// shedding pod stays ready, by choice (the module's doc says why).
pub(super) fn overload_manager() -> Value {
    let memory = "envoy.resource_monitors.cgroup_memory";
    let at = |name: &str, value: f64| json!({ "name": name, "triggers": [{ "name": memory, "threshold": { "value": value } }] });
    json!({
        "refresh_interval": "0.25s",
        "resource_monitors": [
            {
                "name": "envoy.resource_monitors.global_downstream_max_connections",
                "typed_config": {
                    "@type": format!("{TYPE_URL}/envoy.extensions.resource_monitors.downstream_connections.v3.DownstreamConnectionsConfig"),
                    "max_active_downstream_connections": MAX_CONNECTIONS,
                },
            },
            {
                "name": memory,
                "typed_config": {
                    "@type": format!("{TYPE_URL}/envoy.extensions.resource_monitors.cgroup_memory.v3.CgroupMemoryConfig"),
                },
            },
        ],
        "actions": [
            at("envoy.overload_actions.shrink_heap", SHRINK_AT),
            at("envoy.overload_actions.stop_accepting_requests", SHED_AT),
        ],
        "loadshed_points": [
            at("envoy.load_shed_points.tcp_listener_accept", SHED_AT),
        ],
    })
}

/// A secret read from a credential bundle that the kubelet writes and
/// rotates: the file source watches the directory, as Agent Substrate's own
/// router does.
pub(super) fn secret(name: &str, dir: &str) -> Value {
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

/// The mutations that drop every header a caller sent that begins with one
/// of [`CALLER_PREFIXES`].
fn strip_caller_prefixes() -> Vec<Value> {
    CALLER_PREFIXES
        .iter()
        .map(|prefix| json!({ "remove_on_match": { "key_matcher": { "prefix": prefix } } }))
        .collect()
}

/// What the door's own listener drops before a route is chosen: the
/// caller's steering headers, the caller's request id, so that the
/// connection manager makes the door's own (CI's job `door` saw a caller's
/// `x-request-id` reach the router while the door only declined to keep it),
/// what the caller wrote of its own address, so that the connection
/// manager's `x-forwarded-for` holds the address the caller connected from
/// and nothing else, and the caller's cookies.
fn edge_mutations() -> Vec<Value> {
    let mut mutations = strip_caller_prefixes();
    mutations.push(json!({ "remove": "x-request-id" }));
    mutations.extend(CALLER_ADDRESS.iter().map(|h| json!({ "remove": h })));
    mutations.push(json!({ "remove": COOKIE }));
    mutations
}

/// An early header mutation: it runs before a route is chosen and before
/// any filter.
pub(super) fn early_mutation(mutations: Vec<Value>) -> Value {
    json!([{
        "name": "envoy.http.early_header_mutation.header_mutation",
        "typed_config": {
            "@type": format!("{TYPE_URL}/envoy.extensions.http.early_header_mutation.header_mutation.v3.HeaderMutation"),
            "mutations": mutations,
        },
    }])
}

/// Where a token is read: `Authorization: Bearer <token>`, and nowhere else.
/// Naming it turns off Envoy's other default place, the query parameter
/// [`TOKEN_QUERY`]. With `forward` false, Envoy removes the header once the
/// token is verified.
pub(super) fn bearer() -> Value {
    json!([{ "name": "Authorization", "value_prefix": "Bearer " }])
}

/// A list of header names as Envoy matches them, each whole.
fn names(headers: &[&str]) -> Value {
    json!({ "patterns": headers.iter().map(|h| json!({ "exact": h })).collect::<Vec<_>>() })
}

fn listeners(teams: &BTreeSet<&Name>, issuer: &str, substrate: &str, version: &str) -> Value {
    let mut filters = vec![
        // Before a route is chosen the caller's headers went (the early
        // mutation of the connection manager). What the connection manager
        // itself added since, such as `x-envoy-external-address`, goes too,
        // so that nothing of the kind reaches the router.
        // A token in the query is no way in, and goes nowhere: the
        // parameter goes before the token filter reads the request.
        // The first filter is the last to see an answer: it drops
        // `set-cookie` and every `x-envoy-*` header from every answer, the
        // agent's and the router's, the driver's, and the refusals of the
        // filters after it.
        json!({
            "name": STRIP_FILTER,
            "typed_config": {
                "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.header_mutation.v3.HeaderMutation"),
                "mutations": {
                    "request_mutations": strip_caller_prefixes(),
                    "query_parameter_mutations": [{ "remove": TOKEN_QUERY }],
                    "response_mutations": [
                        { "remove": SET_COOKIE },
                        { "remove_on_match": { "key_matcher": { "prefix": ENVOY_PREFIX } } },
                    ],
                },
            },
        }),
        // Second, so that it sees an answer just before the first drops its
        // `x-envoy-*` headers: what the router's own Envoy said is kept for
        // the driver's access log, as metadata, and reaches no caller.
        json!({
            "name": ANSWER_METADATA_FILTER,
            "typed_config": {
                "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.header_to_metadata.v3.Config"),
                "response_rules": [{
                    "header": "x-envoy-upstream-service-time",
                    "on_header_present": {
                        "metadata_namespace": ANSWER_METADATA,
                        "key": "upstream_service_time",
                        "type": "STRING",
                    },
                    "remove": false,
                }],
            },
        }),
        drop_foreign_filter(),
        drop_location_filter(),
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
                        "from_headers": bearer(),
                        "forward": false,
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
                    "actor": actor_provider(substrate, AUDIENCE, ACTOR_CLAIMS),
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
    // Third, where the door holds agents, so that it sees an answer after
    // every `tenir-door-*` header the agent or a driver set is gone, and
    // before the first drops the router's `x-envoy-upstream-service-time`:
    // on a candidate route alone, the answer that carried it is the
    // agent's own, and the door says so. A door with no agent renders as
    // it did.
    if !teams.is_empty() {
        filters.insert(2, mark_agent_filter());
    }
    // One authorisation filter for each team, off until a route turns it on:
    // a request is asked about at its own team's driver and no other's.
    for team in teams {
        filters.push(json!({
            "name": authz_filter(team),
            "disabled": true,
            "typed_config": {
                "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.ext_authz.v3.ExtAuthz"),
                "transport_api_version": "V3",
                "grpc_service": { "envoy_grpc": { "cluster_name": driver_cluster(team) }, "timeout": DRIVER_ANSWER_TIMEOUT },
                // Never a request without the driver's answer.
                "failure_mode_allow": false,
                "metadata_context_namespaces": [CLAIMS_NAMESPACE],
                // The driver gets the verified claims, and no credential of
                // the caller's.
                "disallowed_headers": names(KEPT_FROM_DRIVER),
                "status_on_error": { "code": "ServiceUnavailable" },
                // A driver's answer may set `ate-target-actor` and no other
                // request header, nor remove one: an answer that tries is
                // refused, the request with it (500), never passed on
                // without the header. The response headers it sets, and the
                // status and body of a refusal, are held by no rule: this
                // Envoy has none for them over gRPC (the module's docs).
                "validate_mutations": true,
                "decoder_header_mutation_rules": {
                    "allow_expression": { "regex": literal(TARGET_HEADER) },
                    "disallow_all": true,
                    "disallow_is_error": true,
                },
            },
        }));
    }
    filters.push(mark_foreign_filter());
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
    // requests that finish. The log of a request goes to the driver of the
    // team in the metadata of the route it took: configuration, which no
    // header changes. A request with no route, refused before one was
    // chosen, has no such metadata, and no driver gets its log.
    let access_log: Vec<Value> = teams
        .iter()
        .map(|team| {
            json!({
                "name": "envoy.access_loggers.http_grpc",
                "filter": { "extension_filter": {
                    "name": "envoy.access_loggers.extension_filters.cel",
                    "typed_config": {
                        "@type": format!("{TYPE_URL}/envoy.extensions.access_loggers.filters.cel.v3.ExpressionFilter"),
                        "expression": format!("xds.route_metadata.filter_metadata['{ROUTE_METADATA}']['team'] == '{team}'"),
                    },
                } },
                "typed_config": {
                    "@type": format!("{TYPE_URL}/envoy.extensions.access_loggers.grpc.v3.HttpGrpcAccessLogConfig"),
                    "common_config": {
                        "log_name": format!("door-{team}"),
                        "transport_api_version": "V3",
                        "grpc_service": { "envoy_grpc": { "cluster_name": driver_cluster(team) } },
                    },
                    // The route's name says which agent and which route.
                    "additional_request_headers_to_log": ["tenir-session", TARGET_HEADER],
                },
            })
        })
        .collect();
    json!({
        // The version of the file, which Envoy's readout
        // `listener_manager.lds.version_text` takes once it applied every
        // listener of it ([`STATUS_LOADED`]).
        "version_info": version,
        "resources": [
            {
                "@type": format!("{TYPE_URL}/envoy.config.listener.v3.Listener"),
                "name": "door",
                "address": { "socket_address": { "address": "0.0.0.0", "port_value": 8443 } },
                // The listener the pod's stop drains, and the only one
                // (`inboundonly`, [`stop_command`]): the probe, status and
                // stop listeners go on answering as they were.
                "traffic_direction": "INBOUND",
                // What the door buffers for one caller's connection, each
                // way, before it stops reading.
                "per_connection_buffer_limit_bytes": BUFFER_LIMIT_BYTES,
                "filter_chains": [{
                    // A caller that opens a connection and never finishes
                    // its TLS handshake has it closed.
                    "transport_socket_connect_timeout": HANDSHAKE_WITHIN,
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
                            // A request's headers arrive in time, or its
                            // connection is closed.
                            "request_headers_timeout": REQUEST_HEADERS_WITHIN,
                            // A caller's HTTP/2 connection carries a bounded
                            // number of requests at once, and may send only
                            // so much before the door reads it.
                            "http2_protocol_options": {
                                "max_concurrent_streams": STREAMS_PER_CONNECTION,
                                "initial_stream_window_size": STREAM_WINDOW_BYTES,
                                "initial_connection_window_size": CONNECTION_WINDOW_BYTES,
                            },
                            // The door is the edge: the caller's address is
                            // the peer's, and external, so its request id is
                            // replaced by the door's own and no header of its
                            // is trusted.
                            "use_remote_address": true,
                            "xff_num_trusted_hops": 0,
                            // No address is internal: one range that holds
                            // no caller's address, since an empty list can
                            // mean Envoy's own private ranges.
                            "internal_address_config": { "unix_sockets": false, "cidr_ranges": [{ "address_prefix": "255.255.255.255", "prefix_len": 32 }] },
                            "generate_request_id": true,
                            "preserve_external_request_id": false,
                            // A connection with no request in flight ends.
                            "common_http_protocol_options": {
                                "headers_with_underscores_action": "REJECT_REQUEST",
                                "idle_timeout": IDLE_CONNECTION,
                            },
                            "early_header_mutation_extensions": early_mutation(edge_mutations()),
                            // One spelling of a path, so that a route's
                            // prefix and the `_tenir` lock see what the
                            // agent would: dot segments and repeated slashes
                            // are resolved, and an escaped slash is refused.
                            "normalize_path": true,
                            "merge_slashes": true,
                            "path_with_escaped_slashes_action": "REJECT_REQUEST",
                            "rds": { "route_config_name": "door_routes", "config_source": file_source("rds.yaml") },
                            "local_reply_config": local_replies(),
                            "access_log": access_log,
                            "http_filters": filters,
                        },
                    }],
                }],
            },
            ready_listener(),
            status_listener(version),
            stop_listener(),
        ],
    })
}

/// The connection manager's mapping of the door's own replies: a refusal of
/// a team's driver (the authorisation filter's reply, response flag `UAEX`)
/// with a status from 300 to 399 becomes a 403, marked with
/// [`DRIVER_REDIRECT_MARK`] so that [`drop_location_filter`] removes its
/// `location`. A driver has no use for a redirect. An agent's
/// answer comes from upstream and is no local reply: its redirect reaches
/// the caller as the agent sent it. A driver that cannot be asked gets its
/// caller a 503 with the same flag, which no 3xx filter matches.
fn driver_redirect_to_refusal() -> Value {
    let status = |op: &str, value: u32, key: &str| {
        json!({ "status_code_filter": { "comparison": {
            "op": op,
            "value": { "default_value": value, "runtime_key": format!("door.driver_redirect.{key}") },
        } } })
    };
    json!({
        "filter": { "and_filter": { "filters": [
            { "response_flag_filter": { "flags": ["UAEX"] } },
            status("GE", 300, "lowest"),
            status("LE", 399, "highest"),
        ] } },
        "status_code": 403,
        "headers_to_add": [
            {
                "header": { "key": DRIVER_REDIRECT_MARK, "value": "driver" },
                "append_action": "OVERWRITE_IF_EXISTS_OR_ADD",
            },
            foreign_mark(),
        ],
    })
}

/// The door's own answer when it could not get the route's team's driver's
/// answer: no replica serves, the driver took longer than
/// [`DRIVER_ANSWER_TIMEOUT`], or it could not be reached. The authorisation
/// filter answers each of them alike, with its `status_on_error` (503), the
/// flag `UAEX` and the details `ext_authz_error`, and no body or header of
/// its own; a driver's refusal has the same flag and the details
/// `ext_authz_denied`. This mapper, matched by those details, gives the
/// answer what the driver gives a passing condition when the question still
/// reaches it: 503, `retry-after` ([`DRIVER_RETRY_AFTER_SECONDS`]), a fixed
/// sentence with the request's id ([`NO_DRIVER_SENTENCE`]), and
/// [`REFUSAL_HEADER`] at [`REFUSAL_NO_DRIVER`]. It comes before the mapper
/// that marks a driver's refusals as foreign, which would remove that
/// header: no driver answered, so no driver set a header on it. An agent's
/// 503 and the router's (`503 still resuming`) come from upstream and are
/// no local reply; a driver's own 503 has other details. CI's job `door`
/// shows each of the three conditions on the real Envoy.
fn no_driver_answer() -> Value {
    json!({
        "filter": { "and_filter": { "filters": [
            { "response_flag_filter": { "flags": ["UAEX"] } },
            { "extension_filter": {
                "name": "envoy.access_loggers.extension_filters.cel",
                "typed_config": {
                    "@type": format!("{TYPE_URL}/envoy.extensions.access_loggers.filters.cel.v3.ExpressionFilter"),
                    "expression": "response.code_details == 'ext_authz_error'",
                },
            } },
        ] } },
        "status_code": 503,
        "body_format_override": {
            "text_format_source": { "inline_string": format!("{NO_DRIVER_SENTENCE}%REQ(X-REQUEST-ID)%\n") },
            "content_type": "text/plain; charset=utf-8",
        },
        "headers_to_add": [
            { "header": { "key": REFUSAL_HEADER, "value": REFUSAL_NO_DRIVER }, "append_action": "OVERWRITE_IF_EXISTS_OR_ADD" },
            { "header": { "key": "retry-after", "value": DRIVER_RETRY_AFTER_SECONDS.to_string() }, "append_action": "OVERWRITE_IF_EXISTS_OR_ADD" },
        ],
    })
}

/// [`FOREIGN_MARK`], as a local reply's mapper or a filter adds it.
fn foreign_mark() -> Value {
    json!({ "header": { "key": FOREIGN_MARK, "value": "1" }, "append_action": "OVERWRITE_IF_EXISTS_OR_ADD" })
}

/// The connection manager's mapping of the door's own replies, in order:
/// a driver's redirect becomes a refusal ([`driver_redirect_to_refusal`]);
/// every other refusal of a driver's (response flag `UAEX`) gets
/// [`FOREIGN_MARK`], as the redirect does, so that [`drop_foreign_filter`]
/// removes every [`DOOR_PREFIX`] header the driver set on it: Envoy sets a
/// refusal's headers from the driver's answer before it maps the reply; and
/// a request refused because its team's budget towards the router is full
/// (response flag `UO`, upstream overflow) gets [`TEAM_FULL_BODY`],
/// [`REFUSAL_HEADER`] and `retry-after` with Envoy's own 503
/// (`team_router_cluster`). Envoy applies the first mapper that matches, and
/// the driver's and the budget's match no reply in common: a driver's answer
/// has the flag `UAEX`, and `UO` comes only from a team's budget, since the
/// door's routes go only to the teams' clusters towards the router. Every
/// other local reply is as Envoy makes it.
fn local_replies() -> Value {
    let add = |key: &str, value: &str| json!({ "header": { "key": key, "value": value }, "append_action": "OVERWRITE_IF_EXISTS_OR_ADD" });
    json!({ "mappers": [
        driver_redirect_to_refusal(),
        no_driver_answer(),
        {
            "filter": { "response_flag_filter": { "flags": ["UAEX"] } },
            "headers_to_add": [foreign_mark()],
        },
        {
            "filter": { "response_flag_filter": { "flags": ["UO"] } },
            "body": { "inline_string": TEAM_FULL_BODY },
            "headers_to_add": [
                add(REFUSAL_HEADER, REFUSAL_TEAM_FULL),
                add("retry-after", &RETRY_AFTER_SECONDS.to_string()),
            ],
        },
    ] })
}

/// The filter that removes `location`, and the mark, from a driver's
/// redirect that [`driver_redirect_to_refusal`] made a 403. It runs on an
/// answer that carries the mark and skips every other, by a matcher on the
/// response's headers: Envoy's mapping of local replies can add a header and
/// cannot remove one. No agent's answer carries the mark: its team's cluster
/// towards the router drops every [`DOOR_PREFIX`] header from it.
fn drop_location_filter() -> Value {
    json!({
        "name": DROP_LOCATION_FILTER,
        "typed_config": {
            "@type": format!("{TYPE_URL}/envoy.extensions.common.matching.v3.ExtensionWithMatcher"),
            "extension_config": {
                "name": DROP_LOCATION_FILTER,
                "typed_config": {
                    "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.header_mutation.v3.HeaderMutation"),
                    "mutations": { "response_mutations": [
                        { "remove": "location" },
                        { "remove": DRIVER_REDIRECT_MARK },
                    ] },
                },
            },
            "xds_matcher": { "matcher_list": { "matchers": [{
                "predicate": { "not_matcher": { "single_predicate": {
                    "input": {
                        "name": "mark",
                        "typed_config": {
                            "@type": format!("{TYPE_URL}/envoy.type.matcher.v3.HttpResponseHeaderMatchInput"),
                            "header_name": DRIVER_REDIRECT_MARK,
                        },
                    },
                    "value_match": { "exact": "driver" },
                } } },
                "on_match": { "action": {
                    "name": "skip",
                    "typed_config": {
                        "@type": format!("{TYPE_URL}/envoy.extensions.filters.common.matcher.action.v3.SkipFilter"),
                    },
                } },
            }] } },
        },
    })
}

/// An answer's header, as a matcher reads it.
fn answer_header(header: &str) -> Value {
    json!({
        "name": header,
        "typed_config": {
            "@type": format!("{TYPE_URL}/envoy.type.matcher.v3.HttpResponseHeaderMatchInput"),
            "header_name": header,
        },
    })
}

/// A filter that makes `mutations` on an answer, and skips every answer that
/// `skip` matches.
fn answer_mutation_unless(name: &str, mutations: Value, skip: Value) -> Value {
    json!({
        "name": name,
        "typed_config": {
            "@type": format!("{TYPE_URL}/envoy.extensions.common.matching.v3.ExtensionWithMatcher"),
            "extension_config": {
                "name": name,
                "typed_config": {
                    "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.header_mutation.v3.HeaderMutation"),
                    "mutations": { "response_mutations": mutations },
                },
            },
            "xds_matcher": { "matcher_list": { "matchers": [{
                "predicate": skip,
                "on_match": { "action": {
                    "name": "skip",
                    "typed_config": {
                        "@type": format!("{TYPE_URL}/envoy.extensions.filters.common.matcher.action.v3.SkipFilter"),
                    },
                } },
            }] } },
        },
    })
}

/// The filter that marks, with [`FOREIGN_MARK`], every answer but the door's
/// own refusals, for a full budget and without the driver. It comes
/// after the drivers' filters, so it sees an answer before they add the
/// driver's headers to it, and what it sees with [`REFUSAL_HEADER`] at
/// [`REFUSAL_TEAM_FULL`] or [`REFUSAL_NO_DRIVER`] is the door's own refusal
/// alone (the second is a local reply of the authorisation filter that no
/// driver answered, mapped by [`local_replies`] with no mark): an agent's answer lost its [`DOOR_PREFIX`] headers in its
/// team's cluster (`team_router_cluster`), and a driver's refusal carries the
/// mark already ([`local_replies`]). A driver's answer can add headers to
/// an answer and cannot remove one, so the mark stays on every answer it
/// was put on, and [`drop_foreign_filter`] then removes every
/// [`DOOR_PREFIX`] header from it, the driver's too.
fn mark_foreign_filter() -> Value {
    let refusal = |value: &str| {
        json!({ "single_predicate": {
            "input": answer_header(REFUSAL_HEADER),
            "value_match": { "exact": value },
        } })
    };
    answer_mutation_unless(
        MARK_FOREIGN_FILTER,
        json!([{ "append": foreign_mark() }]),
        json!({ "or_matcher": { "predicate": [
            refusal(REFUSAL_TEAM_FULL),
            refusal(REFUSAL_NO_DRIVER),
        ] } }),
    )
}

/// The filter that marks an agent's own answer on a candidate route: off
/// by default, with nothing of its own; a candidate route turns it on with
/// its mutation ([`candidate_route_filters`]).
fn mark_agent_filter() -> Value {
    json!({
        "name": MARK_AGENT_FILTER,
        "disabled": true,
        "typed_config": {
            "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.header_mutation.v3.HeaderMutation"),
        },
    })
}

/// What [`mark_agent_filter`] adds on a candidate route:
/// [`AGENT_ANSWER_HEADER`] with the router's
/// `x-envoy-upstream-service-time`, which Envoy leaves out where it comes
/// out empty, as it does on an answer that carried none.
fn agent_answer_mark() -> Value {
    json!({
        "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.header_mutation.v3.HeaderMutationPerRoute"),
        "mutations": { "response_mutations": [{ "append": {
            "header": {
                "key": AGENT_ANSWER_HEADER,
                "value": "%RESP(x-envoy-upstream-service-time)%",
            },
            "append_action": "OVERWRITE_IF_EXISTS_OR_ADD",
            "keep_empty_value": false,
        } }] },
    })
}

/// The filter that removes every [`DOOR_PREFIX`] header from an answer that
/// carries [`FOREIGN_MARK`], with any value, the mark among them; it skips
/// an answer without it, which is the door's own refusal for a full budget.
/// It comes before the drivers' filters, so it sees what a driver added.
fn drop_foreign_filter() -> Value {
    answer_mutation_unless(
        DROP_FOREIGN_FILTER,
        json!([{ "remove_on_match": { "key_matcher": { "prefix": DOOR_PREFIX } } }]),
        json!({ "not_matcher": { "single_predicate": {
            "input": answer_header(FOREIGN_MARK),
            // The matcher's own regex type requires its engine named.
            "value_match": { "safe_regex": { "google_re2": {}, "regex": ".*" } },
        } } }),
    )
}

/// The router filter. It adds no `x-envoy-*` header of its own to what it
/// sends on.
pub(super) fn router_filter() -> Value {
    json!({
        "name": "envoy.filters.http.router",
        "typed_config": {
            "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.router.v3.Router"),
            "suppress_envoy_headers": true,
        },
    })
}

/// The listener the kubelet's readiness probe calls: Envoy answers it
/// itself, so a pod is ready while Envoy serves. It has no route to anything.
pub(super) fn ready_listener() -> Value {
    json!({
        "@type": format!("{TYPE_URL}/envoy.config.listener.v3.Listener"),
        "name": "ready",
        "address": { "socket_address": { "address": "0.0.0.0", "port_value": READY_PORT } },
        // The kubelet's probe and the keeper's checks are answered while the
        // agents' listener is at its cap of connections, and while the door
        // sheds requests for memory (`overload_manager`).
        "ignore_global_conn_limit": true,
        "bypass_overload_manager": true,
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
                                    "match": { "path": READY_PATH },
                                    "direct_response": { "status": 200, "body": { "inline_string": "serving\n" } },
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

/// The stop listener ([`STOP_PORT`]), on the loopback address: two fixed
/// paths of the admin interface, each for one method and with no query, and
/// 404 for anything else.
pub(super) fn stop_listener() -> Value {
    let to_admin = |path: &str, method: &str, admin: &str| {
        json!({
            "match": {
                "path": path,
                "headers": [
                    { "name": ":path", "string_match": { "exact": path } },
                    { "name": ":method", "string_match": { "exact": method } },
                ],
            },
            "route": { "cluster": ADMIN_CLUSTER, "prefix_rewrite": admin, "timeout": "5s" },
        })
    };
    json!({
        "@type": format!("{TYPE_URL}/envoy.config.listener.v3.Listener"),
        "name": "stop",
        "address": { "socket_address": { "address": "127.0.0.1", "port_value": STOP_PORT } },
        // Answered while the agents' listener is at its cap of connections,
        // and while the door sheds requests for memory, like the probe's.
        "ignore_global_conn_limit": true,
        "bypass_overload_manager": true,
        "filter_chains": [{
            "filters": [{
                "name": "envoy.filters.network.http_connection_manager",
                "typed_config": {
                    "@type": format!("{TYPE_URL}/envoy.extensions.filters.network.http_connection_manager.v3.HttpConnectionManager"),
                    "stat_prefix": "stop",
                    "codec_type": "HTTP1",
                    "route_config": {
                        "name": "stop",
                        "virtual_hosts": [{
                            "name": "stop",
                            "domains": ["*"],
                            "routes": [
                                to_admin(STOP_DRAIN_PATH, "POST", DRAIN_ADMIN_PATH),
                                to_admin(STOP_ACTIVE_PATH, "GET", ACTIVE_ADMIN_PATH),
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

/// The status listener, for the keeper. Its requests take the status routes
/// of the routes file, and only those: it sets [`STATUS_HEADER`] to the
/// version of this file before a route is chosen, and every status route
/// requires the header, while the door's own listener drops it.
fn status_listener(version: &str) -> Value {
    json!({
        "@type": format!("{TYPE_URL}/envoy.config.listener.v3.Listener"),
        "name": "status",
        "address": { "socket_address": { "address": "0.0.0.0", "port_value": STATUS_PORT } },
        // The kubelet's probe and the keeper's checks are answered while the
        // agents' listener is at its cap of connections, and while the door
        // sheds requests for memory (`overload_manager`).
        "ignore_global_conn_limit": true,
        "bypass_overload_manager": true,
        "filter_chains": [{
            "filters": [{
                "name": "envoy.filters.network.http_connection_manager",
                "typed_config": {
                    "@type": format!("{TYPE_URL}/envoy.extensions.filters.network.http_connection_manager.v3.HttpConnectionManager"),
                    "stat_prefix": "status",
                    "codec_type": "AUTO",
                    "early_header_mutation_extensions": early_mutation(vec![json!({ "append": {
                        "header": { "key": STATUS_HEADER, "value": version },
                        "append_action": "OVERWRITE_IF_EXISTS_OR_ADD",
                    } })]),
                    "rds": { "route_config_name": "door_routes", "config_source": file_source("rds.yaml") },
                    "http_filters": [router_filter()],
                },
            }],
        }],
    })
}

/// The cluster of an upstream that Envoy calls over TLS, which the
/// `servicedns` trust bundle verifies by its exact name. `client` has the
/// door present its pod certificate.
pub(super) fn tls_cluster(name: &str, host: &str, port: u16, client: bool, http2: bool) -> Value {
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

/// The cluster of a team's session driver, which holds every replica and
/// sends the door's questions and access log to the one that leads.
///
/// - The team's Service is headless, so Envoy's DNS cluster extension,
///   with each address an endpoint of its own (`STRICT_DNS`'s way), makes
///   each ready replica's address a host of the cluster, every
///   [`DRIVER_DNS_REFRESH`], and each replica must show a certificate for
///   the Service's exact name. The cluster's own `dns_refresh_rate` is
///   deprecated in this Envoy in favour of the extension, and the door's
///   Envoy moves with Agent Substrate.
/// - Envoy asks each host every [`DRIVER_HEALTH_INTERVAL`], by gRPC's health
///   protocol for [`DRIVER_HEALTH_SERVICE`], on the driver's port and over
///   the same TLS. One `SERVING` makes a host healthy; one other answer, or
///   none within [`DRIVER_HEALTH_TIMEOUT`], makes it unhealthy, so the door
///   takes a replica as serving for at most 2 s after it last worked out
///   `SERVING`, and then for the time Envoy takes to tell its workers, and a
///   question already on its way still arrives
///   ([`DRIVER_HEALTH_INTERVAL`]'s arithmetic). It drops a replica whose
///   process stopped within an interval and a timeout, 1.5 s. Each change
///   reaches Envoy's workers at once: by default Envoy holds every change
///   that follows another within a second, so a new leader that answered
///   `SERVING` in the same round as the old one's `NOT_SERVING` waited a
///   second longer (CI's job `door`, run 48444103819). The job fails if the
///   window comes back: the old leader is asked after its `NOT_SERVING`
///   (run 48550230165), or callers are refused after the new one's
///   `SERVING` (run 48551286843, the case "a handover").
/// - The access log's stream stays open on the replica it began with, even
///   once that replica is unhealthy (run 48444103819): a replica that stops
///   leading ends its streams, and Envoy opens the next on the leader. A
///   replica whose node is gone ends nothing: the door's HTTP/2 PINGs close
///   its connections within 5.45 s ([`DRIVER_KEEPALIVE_INTERVAL`]).
/// - Nothing reaches a host that is not healthy. Panic mode, which would
///   send to every host once half of them fail, is off; a host that DNS adds
///   is left out until its first check passes; and the checks keep their
///   pace when the cluster has had no traffic, where Envoy would otherwise
///   check once a minute.
/// - With no healthy host the authorisation filter cannot ask, and refuses
///   the request as when no driver answers (`status_on_error`, 503).
fn leader_cluster(team: &Name) -> Value {
    let host = driver_host(team);
    let mut cluster = tls_cluster(&driver_cluster(team), &host, DRIVER_PORT, true, true);
    let fields = cluster.as_object_mut().expect("a cluster is an object");
    // Envoy's DNS cluster extension, where the cluster's own
    // `dns_refresh_rate` is deprecated: each address a host of its own, as
    // `STRICT_DNS` made it.
    fields.remove("type");
    fields.insert(
        "cluster_type".into(),
        json!({
            "name": "envoy.clusters.dns",
            "typed_config": {
                "@type": format!("{TYPE_URL}/envoy.extensions.clusters.dns.v3.DnsCluster"),
                "dns_refresh_rate": DRIVER_DNS_REFRESH,
                "all_addresses_in_single_endpoint": false,
            },
        }),
    );
    fields.insert(
        "common_lb_config".into(),
        json!({
            "healthy_panic_threshold": { "value": 0.0 },
            "ignore_new_hosts_until_first_hc": true,
            "update_merge_window": "0s",
        }),
    );
    fields.insert(
        "health_checks".into(),
        json!([{
            "timeout": DRIVER_HEALTH_TIMEOUT,
            "interval": DRIVER_HEALTH_INTERVAL,
            "no_traffic_interval": DRIVER_HEALTH_INTERVAL,
            "no_traffic_healthy_interval": DRIVER_HEALTH_INTERVAL,
            "unhealthy_interval": DRIVER_HEALTH_INTERVAL,
            "unhealthy_threshold": 1,
            "healthy_threshold": 1,
            "grpc_health_check": { "service_name": DRIVER_HEALTH_SERVICE, "authority": host },
            // A health check's connection offers no ALPN unless told to, and
            // the driver speaks gRPC, HTTP/2 alone.
            "tls_options": { "alpn_protocols": ["h2"] },
        }]),
    );
    // A dead peer's connections, and the streams on them, are closed within
    // seconds, not when TCP gives up.
    cluster["typed_extension_protocol_options"]["envoy.extensions.upstreams.http.v3.HttpProtocolOptions"]
        ["explicit_http_config"]["http2_protocol_options"]["connection_keepalive"] = json!({
        "interval": DRIVER_KEEPALIVE_INTERVAL,
        "timeout": DRIVER_KEEPALIVE_TIMEOUT,
    });
    cluster
}

/// The cluster that marks the clusters file with its version: the route for
/// `/routes/<version>` goes to it, and it reaches this pod's readiness
/// listener, which answers from Envoy itself.
pub(super) fn version_cluster(version: &str) -> String {
    format!("routes-{version}")
}

/// A team's budget towards Agent Substrate's router: how many of the team's
/// requests may be in flight there at once, and, as many again, how many may
/// wait for their connection to the router to be made.
///
/// One running session of an agent can usefully have
/// [`REQUESTS_PER_SESSION`] (8) requests in flight; at most `atOnce` of its
/// sessions run at once, and never more than `sessions.max` exist. A request
/// for a session that is not running waits at the router for one to be
/// resumed, so more than that in flight buys a team nothing. A team's budget
/// is the sum over its agents of 8 × min(`atOnce`, `sessions.max`), at least
/// [`TEAM_BUDGET_FLOOR`] (32) and at most [`TEAM_BUDGET_CEILING`] (1024).
/// With the packs fixture's two teams: claims, one agent with `atOnce` 4,
/// 8 × 4 = 32; growth, one agent with `atOnce` 10 and `sessions.max` 100,
/// 8 × 10 = 80.
///
/// What bounds it below the ceiling is the team's charter, which the gate
/// reads (`tenir-charter`, `evaluate.rs`): an agent's `atOnce` sessions,
/// each at the agent's CPU and memory, must fit the team's allocation of CPU
/// and memory beside the team's other workloads, and its `sessions.max`,
/// with the team's other agents', must fit the team's cap of sessions when
/// the charter sets one. A team whose allocation lets it run 128 sessions
/// at once reaches the ceiling. Nothing bounds the sum over teams: each
/// team's budget is its own, and with many teams their budgets together can
/// pass what the router, the door's connections and its memory hold, all of
/// which every team shares (the module's doc).
pub fn team_budget<'a>(agents: impl IntoIterator<Item = &'a Agent>) -> u32 {
    let wanted: u64 = agents
        .into_iter()
        .map(|a| u64::from(REQUESTS_PER_SESSION) * u64::from(a.at_once.min(a.sessions_max)))
        .sum();
    u32::try_from(wanted)
        .unwrap_or(u32::MAX)
        .clamp(TEAM_BUDGET_FLOOR, TEAM_BUDGET_CEILING)
}

/// The name of a team's cluster towards Agent Substrate's router.
fn router_cluster(team: &Name) -> String {
    format!("router_{team}")
}

/// A team's own cluster towards Agent Substrate's router: the router's one
/// address, over mTLS with the door's pod certificate, as every team's
/// cluster, so that the router admits the door as it did before, by the
/// door's SPIFFE identity. What differs is the budget: each
/// team's requests count against its own thresholds, and a team whose agent
/// answers slowly fills its own and no other's.
///
/// The router is called over HTTP/1.1, one request on a connection at a
/// time. The budget is two thresholds, each [`team_budget`]:
///
/// - `max_requests`, the team's requests in flight at the router. Up to it,
///   a request goes to the router at once, on a connection of the team's own
///   that is idle or that the door makes for it.
/// - `max_pending_requests`, the team's requests waiting for their
///   connection to be made. A burst up to the budget from one caller, on a
///   cluster with no connection open, waits there for its connections and
///   is served whole.
/// - Past the requests in flight, a request is refused at once, with the
///   door's 503, [`TEAM_FULL_BODY`], [`REFUSAL_HEADER`] and `retry-after`
///   (`local_replies`), and the router sees nothing of it. It does not wait
///   for one of the team's requests to finish: Envoy 1.39.5 refuses a
///   request that finds a connection ready while `max_requests` is full
///   (`ConnPoolImplBase::attachStreamToClient`, readout
///   `upstream_rq_active_overflow`), and a waiting request is given a
///   connection as soon as one is made. Past the waiting room too, a request
///   is refused the same way (`upstream_rq_pending_overflow`).
/// - A request that waits for its connection, and finds the requests in
///   flight full once it is made, is refused then (`onUpstreamReady` attaches
///   it through `attachStreamToClient`). So a burst past the budget may open
///   up to a budget of extra connections to the router, made only to refuse;
///   `max_connections` bounds them, and they close when idle.
///
/// The connections are not part of the budget: `max_connections` is above
/// anything the budget can open, so that it never binds. With an idle
/// connection at hand a request takes it, and a connection is made only for
/// a request that waits; so at any moment the team's connections are at
/// most its requests in flight and its requests waiting, 2 × the budget, on
/// each of Envoy's [`WORKERS`] workers, whose pools are their own. A worker
/// keeps its idle connections, which no other worker can use, until
/// [`ROUTER_IDLE_CONNECTION`] passes: had the connections been the budget,
/// as before, one burst's idle connections would have left the next burst a
/// fraction of it. So `max_connections` is 2 × [`WORKERS`] × the budget.
///
/// CI's job `door` shows it on Envoy 1.39.5 with two workers (run
/// 48856501895): 80 of claims' requests at once (budget 32), each on a
/// connection of its own, to an agent that answers after 4 s, got 32
/// answers and 48 refusals, each refusal within 82 ms, and the router held
/// 32 at once. Claims then kept 54 connections open, 32 that served and the
/// rest made for requests that were refused, of a limit of 128 that never
/// bound; how many are made only to refuse varies with timing from run to
/// run. A second burst of 32 on one HTTP/2 connection was served whole and
/// held by the router at once: its worker's idle connections of the flood
/// took most of it, and the door made 7 new ones for the rest, since the
/// other worker's idle connections are not its own. A burst of 100 on one
/// connection to growth (budget 80) got 80 answers and 20 refusals. Every
/// idle connection was closed within the idle time.
///
/// No route of the door retries, and a caller's `x-envoy-retry-on` goes at
/// the edge, so no retry is ever in flight: `max_retries` is 0. The
/// readouts `circuit_breakers.default.remaining_*` say how much of each is
/// left. The cluster buffers at most [`BUFFER_LIMIT_BYTES`] of an answer
/// for each connection before it waits for the caller to read it.
///
/// Among the cluster's upstream filters, which see what the router sends
/// back and not the door's own replies, the first drops every
/// [`DOOR_PREFIX`] header from the agent's answer, so that no agent forges
/// [`REFUSAL_HEADER`]: Envoy makes the refusal for a full budget in the
/// connection manager's router filter, when the pool refuses the request
/// (`UpstreamRequest::onPoolFailure`), and no upstream filter sees it. The
/// last upstream filter must be `upstream_codec`.
///
/// It drops headers, not trailers. No agent's trailer reaches it: the door
/// speaks HTTP/1.1 to the router, and "By default the HTTP/1 codec drops
/// proxied trailers" unless `enable_trailers` is set
/// (<https://www.envoyproxy.io/docs/envoy/v1.39.5/api-v3/config/core/v3/protocol.proto>),
/// which the door does not set. The filter can take trailers ("The response
/// trailer mutations are applied before the response is sent to the
/// downstream client", `response_trailers_mutations`,
/// <https://www.envoyproxy.io/docs/envoy/v1.39.5/api-v3/extensions/filters/http/header_mutation/v3/header_mutation.proto>):
/// a cluster towards the router that carries trailers, HTTP/2 or
/// `enable_trailers`, must drop the same prefix from them there.
///
/// A new agent of the team, or a change of an agent's `atOnce` or
/// `sessions.max`, changes the team's budget and so this cluster, and no
/// other. Envoy warms the new one beside the old: "For updated clusters, the
/// old cluster will continue to exist and serve traffic. When the new
/// cluster has been warmed, it will be atomically swapped with the old
/// cluster such that no traffic interruptions take place"
/// (<https://www.envoyproxy.io/docs/envoy/v1.39.5/intro/arch_overview/upstream/cluster_manager>).
fn team_router_cluster(team: &Name, budget: u32, router: &str) -> Value {
    let mut cluster = tls_cluster(&router_cluster(team), router, 443, true, false);
    cluster["circuit_breakers"] = json!({ "thresholds": [{
        "priority": "DEFAULT",
        "max_connections": router_connections(budget),
        "max_pending_requests": budget,
        "max_requests": budget,
        "max_retries": 0,
        "track_remaining": true,
    }] });
    let options = &mut cluster["typed_extension_protocol_options"]["envoy.extensions.upstreams.http.v3.HttpProtocolOptions"];
    options["common_http_protocol_options"] = json!({ "idle_timeout": ROUTER_IDLE_CONNECTION });
    options["http_filters"] = json!([
        {
            "name": AGENT_STRIP_FILTER,
            "typed_config": {
                "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.header_mutation.v3.HeaderMutation"),
                "mutations": { "response_mutations": [
                    { "remove_on_match": { "key_matcher": { "prefix": DOOR_PREFIX } } },
                    { "remove": RESTORED_HEADER },
                ] },
            },
        },
        {
            "name": "envoy.filters.http.upstream_codec",
            "typed_config": {
                "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.upstream_codec.v3.UpstreamCodec"),
            },
        },
    ]);
    cluster["per_connection_buffer_limit_bytes"] = json!(BUFFER_LIMIT_BYTES);
    cluster
}

/// The most connections a team's budget may hold to the router: its
/// requests in flight and its requests waiting, on each worker
/// (`team_router_cluster`).
pub fn router_connections(budget: u32) -> u32 {
    2 * WORKERS * budget
}

/// A cluster of one address in this pod.
fn local_cluster(name: &str, address: Value) -> Value {
    json!({
        "@type": format!("{TYPE_URL}/envoy.config.cluster.v3.Cluster"),
        "name": name,
        "type": "STATIC",
        "connect_timeout": "2s",
        "load_assignment": {
            "cluster_name": name,
            "endpoints": [{ "lb_endpoints": [{ "endpoint": { "address": address } }] }],
        },
    })
}

/// The key relay beside Envoy, on the pod's loopback address: the API
/// server's keys, and nobody else's.
pub(super) fn key_relay_cluster() -> Value {
    local_cluster(
        "key_relay",
        json!({ "socket_address": { "address": "127.0.0.1", "port_value": KEY_RELAY_PORT } }),
    )
}

/// Envoy's own admin interface, on its socket, for the status listener's
/// routes that read it, such as [`STATUS_LOADED`].
pub(super) fn admin_cluster() -> Value {
    local_cluster(ADMIN_CLUSTER, json!({ "pipe": { "path": ADMIN_SOCKET } }))
}

/// The clusters file's mark of its version, for the status listener.
pub(super) fn marked_cluster(version: &str) -> Value {
    local_cluster(
        &version_cluster(version),
        json!({ "socket_address": { "address": "127.0.0.1", "port_value": READY_PORT } }),
    )
}

fn clusters(budgets: &BTreeMap<&Name, u32>, substrate: &str, version: &str) -> Value {
    let router = format!("atenet-router.{substrate}.svc");
    let idp = format!("idp.{substrate}.svc");
    let mut resources = vec![
        // Agent Substrate's issuer of actor tokens publishes its keys itself.
        tls_cluster("idp", &idp, 443, false, false),
        key_relay_cluster(),
        admin_cluster(),
        marked_cluster(version),
    ];
    // A team's session driver answers the door's questions and receives its
    // access log, on its one port, with the door's certificate: at the
    // replica that leads, which the door finds itself. Each
    // team's requests go to Agent Substrate's router on a budget of the
    // team's own.
    for (team, budget) in budgets {
        resources.push(leader_cluster(team));
        resources.push(team_router_cluster(team, *budget, &router));
    }
    // The version of the file, which Envoy's readout
    // `cluster_manager.cds.version_text` takes once it applied every cluster
    // of it ([`STATUS_LOADED`]).
    json!({ "version_info": version, "resources": resources })
}

/// A route's own metadata: the team whose driver gets its access log, and
/// which of the agent's routes it is.
fn route_metadata(team: &Name, route: &str) -> Value {
    json!({ "filter_metadata": { ROUTE_METADATA: { "team": team.as_str(), "route": route } } })
}

/// What an agent's route turns on: the team's authorisation filter, which
/// tells the driver the route's `mark` in the check's context
/// ([`ROUTE_CONTEXT`]), and the check that the driver's answer names an
/// actor of `team`.
fn agent_route_filters(team: &Name, mark: &str) -> Value {
    json!({
        authz_filter(team): {
            "@type": format!("{TYPE_URL}/envoy.config.route.v3.FilterConfig"),
            "config": {
                "@type": format!("{TYPE_URL}/envoy.extensions.filters.http.ext_authz.v3.ExtAuthzPerRoute"),
                "check_settings": { "context_extensions": { ROUTE_CONTEXT: mark } },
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

/// What the route of a candidate session's suspend turns on: an agent's
/// route's filters, its team's question asked with
/// [`SUSPEND_ANSWER_TIMEOUT`] in place of [`DRIVER_ANSWER_TIMEOUT`], of the
/// same driver.
fn suspend_route_filters(team: &Name, mark: &str) -> Value {
    let mut filters = agent_route_filters(team, mark);
    filters[authz_filter(team)]["config"]["check_settings"]["grpc_service"] = json!({
        "envoy_grpc": { "cluster_name": driver_cluster(team) },
        "timeout": SUSPEND_ANSWER_TIMEOUT,
    });
    filters
}

/// What a candidate route turns on: an agent's route's filters, and the
/// mark of the agent's own answer ([`mark_agent_filter`]).
fn candidate_route_filters(team: &Name, mark: &str) -> Value {
    let mut filters = agent_route_filters(team, mark);
    filters[MARK_AGENT_FILTER] = agent_answer_mark();
    filters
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
    // `_tenir` in any spelling, then `/` or the end of the path: `_tenirx`
    // is the agent's.
    let reserved = format!("{}(/.*)?", any_spelling(RESERVED));
    let candidate_word = &CANDIDATE[1..];
    let version = format!("{base}{CANDIDATE}/{NAME_PATTERN}/");
    let timeout = format!("{}s", agent.answer_seconds);
    // What a wrong driver would let through on a reserved path.
    let refused = json!({ "status": 502, "body": { "inline_string": DRIVER_CALL_BODY } });
    let to_router = |rewrite: Value| -> Value {
        let mut route = json!({ "cluster": router_cluster(team), "timeout": timeout, "host_rewrite_literal": HOST });
        for (key, value) in rewrite.as_object().into_iter().flatten() {
            route[key] = value.clone();
        }
        route
    };
    // `_tenir` in any spelling, then `/suspend` as the call is written, then
    // `/`s or the end of the path. Another spelling of `suspend` reaches
    // the driver too, by the route of the other `_tenir` calls, whose 3 s
    // may run out before a long save is done: its caller reads the door's
    // 503, never a 204 before the save. Every spelling of `suspend` would
    // take a pattern past the bound the longest names keep.
    let suspend = format!("{}/{SUSPEND_CALL}/*", any_spelling(RESERVED));
    vec![
        // A candidate session's suspend: never passed on, and the driver's
        // answer waited for longer, since it comes once the save is in
        // storage.
        json!({
            "name": candidate,
            "match": regex_match(format!("{version}{suspend}")),
            "direct_response": refused,
            "metadata": route_metadata(team, "candidate"),
            "typed_per_filter_config": suspend_route_filters(team, &candidate),
        }),
        // The driver's own calls on a candidate session: never passed on.
        json!({
            "name": candidate,
            "match": regex_match(format!("{version}{reserved}")),
            "direct_response": refused,
            "metadata": route_metadata(team, "candidate"),
            "typed_per_filter_config": agent_route_filters(team, &candidate),
        }),
        // A session on the version the path names, which the driver checks
        // the agent's file holds and only the scenario account may open.
        json!({
            "name": candidate,
            "match": regex_match(format!("{version}.*")),
            "route": to_router(json!({
                "regex_rewrite": { "pattern": { "regex": format!("^{version}") }, "substitution": "/" },
            })),
            "metadata": route_metadata(team, "candidate"),
            "typed_per_filter_config": candidate_route_filters(team, &candidate),
        }),
        // Any other path under `_candidate` names no version.
        json!({
            "match": regex_match(format!("{base}{underscore}{candidate_word}.*")),
            "direct_response": { "status": 404, "body": { "inline_string": NO_SUCH_VERSION_BODY } },
            "typed_per_filter_config": closed_route_filters(),
        }),
        // The driver's own calls on a session: never passed on.
        json!({
            "name": serving,
            "match": regex_match(format!("{base}{reserved}")),
            "direct_response": refused,
            "metadata": route_metadata(team, "serving"),
            "typed_per_filter_config": agent_route_filters(team, &serving),
        }),
        // The agent.
        json!({
            "name": serving,
            "match": { "prefix": format!("/{team}/{}/", agent.name) },
            "route": to_router(json!({ "prefix_rewrite": "/" })),
            "metadata": route_metadata(team, "serving"),
            "typed_per_filter_config": agent_route_filters(team, &serving),
        }),
    ]
}

/// The status listener's routes, for `version`: they take a request only
/// when [`STATUS_HEADER`] is on it, which the status listener alone sets,
/// and the route for `/routes/<version>` only when the header holds that
/// version: the listeners' mark meets the routes' own, and the route goes to
/// the clusters' ([`STATUS_PORT`]).
fn status_routes(version: &str, substrate: &str) -> Vec<Value> {
    let on = || json!([{ "name": STATUS_HEADER, "present_match": true }]);
    vec![
        json!({
            "match": {
                "path": format!("{STATUS_ROUTES}{version}"),
                "headers": [{ "name": STATUS_HEADER, "string_match": { "exact": version } }],
            },
            "route": { "cluster": version_cluster(version), "prefix_rewrite": READY_PATH, "timeout": "5s" },
            "typed_per_filter_config": closed_route_filters(),
        }),
        // The versions Envoy applied whole: a GET of this exact path, with
        // no query (`:path` holds the query), to one fixed path of the admin
        // interface. No other path of the status listener reaches it.
        json!({
            "match": {
                "path": STATUS_LOADED,
                "headers": [
                    { "name": STATUS_HEADER, "present_match": true },
                    { "name": ":path", "string_match": { "exact": STATUS_LOADED } },
                    { "name": ":method", "string_match": { "exact": "GET" } },
                ],
            },
            "route": { "cluster": ADMIN_CLUSTER, "prefix_rewrite": LOADED_ADMIN_PATH, "timeout": "5s" },
            "typed_per_filter_config": closed_route_filters(),
        }),
        json!({
            "match": { "path": STATUS_POD_KEYS, "headers": on() },
            "route": { "cluster": "key_relay", "prefix_rewrite": KEY_RELAY_PATH, "timeout": "5s" },
            "typed_per_filter_config": closed_route_filters(),
        }),
        json!({
            "match": { "path": STATUS_ACTOR_KEYS, "headers": on() },
            "route": {
                "cluster": "idp",
                "prefix_rewrite": "/openid/v1/jwks",
                "host_rewrite_literal": format!("idp.{substrate}.svc"),
                "timeout": "5s",
            },
            "typed_per_filter_config": closed_route_filters(),
        }),
        // Anything else on the status listener, an older version among it.
        json!({
            "match": { "prefix": "/", "headers": on() },
            "direct_response": { "status": 404, "body": { "inline_string": "not these routes\n" } },
            "typed_per_filter_config": closed_route_filters(),
        }),
    ]
}

/// The door's routes, with the status routes of `version`.
fn routes(agents: &[Agent], substrate: &str, version: &str) -> Value {
    let mut all = status_routes(version, substrate);
    all.extend(agents.iter().flat_map(agent_routes));
    all.push(json!({
        "match": { "prefix": "/" },
        "direct_response": { "status": 404, "body": { "inline_string": NO_SUCH_AGENT_BODY } },
        "typed_per_filter_config": closed_route_filters(),
    }));
    json!({
        "version_info": version,
        "resources": [{
            "@type": format!("{TYPE_URL}/envoy.config.route.v3.RouteConfiguration"),
            "name": "door_routes",
            "virtual_hosts": [{ "name": SERVICE, "domains": ["*"], "routes": all }],
            // A caller's credentials for the door reach neither the router
            // nor the agent: the token filter removes the token it
            // verified, and this the rest, whatever a filter did before.
            "request_headers_to_remove": KEPT_FROM_UPSTREAM,
        }],
    })
}

/// A value as YAML, in one stable form, a long line staying one line.
pub(super) fn yaml(value: &Value) -> String {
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
    use tenir_record::agent::DRIVER_SERVE_LEAD_MS;

    fn agent(team: &str, name: &str, seconds: u64, callers: &[&str]) -> Agent {
        Agent {
            team: Name::new(team).unwrap(),
            name: Name::new(name).unwrap(),
            answer_seconds: seconds,
            callers: callers.iter().map(|c| Caller::parse(c).unwrap()).collect(),
            at_once: 4,
            sessions_max: 100,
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

    /// A duration as Envoy reads it, `2s` or `0.5s`, in milliseconds.
    fn millis(text: &str) -> u64 {
        let seconds: f64 = text.strip_suffix('s').unwrap().parse().unwrap();
        (seconds * 1000.0).round() as u64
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

    fn all_routes(config: &Config) -> Vec<Value> {
        resources(config, "rds.yaml")[0]["virtual_hosts"][0]["routes"]
            .as_array()
            .unwrap()
            .clone()
    }

    /// The routes a request on the door's own listener can take: never one
    /// that needs the status listener's header, which the listener drops.
    fn route_list(config: &Config) -> Vec<Value> {
        all_routes(config)
            .into_iter()
            .filter(|r| r["match"].get("headers").is_none())
            .collect()
    }

    /// The routes a request on the status listener can take: the status
    /// listener's header is on every one of its requests.
    fn status_list(config: &Config) -> Vec<Value> {
        all_routes(config)
            .into_iter()
            .filter(|r| r["match"]["headers"][0]["name"] == STATUS_HEADER)
            .collect()
    }

    /// What a route tells its team's driver of itself, in the check's
    /// context.
    fn mark(route: &Value) -> String {
        let per = route["typed_per_filter_config"].as_object().unwrap();
        let (_, authz) = per
            .iter()
            .find(|(k, _)| k.starts_with("ext_authz_"))
            .unwrap_or_else(|| panic!("no driver asked: {route}"));
        authz["config"]["check_settings"]["context_extensions"][ROUTE_CONTEXT]
            .as_str()
            .unwrap()
            .to_owned()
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
                } else if let Some(exact) = m["path"].as_str() {
                    bare == exact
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
        assert_eq!(routes.len(), 3 * 6 + 1, "six routes for each agent");
        for (path, timeout) in [
            ("/claims/triage-helper/x", "60s"),
            ("/growth/release-helper/x", "300s"),
            ("/growth/second-agent/x", "30s"),
        ] {
            let route = pick(&routes, path);
            let team = path.split('/').nth(1).unwrap();
            assert_eq!(
                route["route"]["cluster"],
                format!("router_{team}"),
                "the team's own budget"
            );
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
                let team = agent.split('/').next().unwrap();
                assert_eq!(
                    route["route"]["cluster"],
                    format!("router_{team}"),
                    "{path}"
                );
                assert_eq!(route["route"]["timeout"], timeout);
                assert_eq!(rewritten(route, &path), "/chat?x=1", "{path}");
                assert_eq!(mark(route), format!("{agent}/_candidate"));
                assert_eq!(route["name"], format!("{agent}/_candidate"));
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
                format!("/{agent}/%5Ftenir/session"),
                format!("/{agent}/%5ftenir/session"),
                format!("/{agent}/_%74enir/session"),
                format!("/{agent}/_%74%65%6e%69%72/session"),
                format!("/{agent}/_TENIR/session"),
                format!("/{agent}/_Tenir"),
                format!("/{agent}/%5F%54enir/suspend"),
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
            for path in [
                format!("/{agent}/x/_tenir/y"),
                format!("/{agent}/_tenirx"),
                format!("/{agent}/_tenir-notes/y"),
                format!("/{agent}/_candidate/v1/_tenirx"),
            ] {
                let team = agent.split('/').next().unwrap();
                assert_eq!(
                    pick(&routes, &path)["route"]["cluster"],
                    format!("router_{team}"),
                    "{path}"
                );
            }
        }
    }

    #[test]
    fn a_candidate_session_s_suspend_alone_waits_longer_for_the_same_driver() {
        let routes = route_list(&config(&two(), "ate-system", DEFAULT_ISSUER));
        let service = |route: &Value, team: &str| {
            route["typed_per_filter_config"][format!("ext_authz_{team}")]["config"]
                ["check_settings"]
                .get("grpc_service")
                .cloned()
        };
        for agent in ["claims/triage-helper", "growth/release-helper"] {
            let team = agent.split('/').next().unwrap();
            for path in [
                format!("/{agent}/_candidate/v1/_tenir/suspend"),
                format!("/{agent}/_candidate/v1/_tenir/suspend/"),
                format!("/{agent}/_candidate/v1/_tenir/suspend?x=1"),
                format!("/{agent}/_candidate/v1a2b3c4d/%5Ftenir/suspend"),
                format!("/{agent}/_candidate/v1/_TENIR/suspend//"),
            ] {
                let route = pick(&routes, &path);
                assert!(route.get("route").is_none(), "{path} is passed on: {route}");
                assert_eq!(route["direct_response"]["status"], 502, "{path}");
                assert_eq!(mark(route), format!("{agent}/_candidate"), "{path}");
                assert_eq!(
                    service(route, team),
                    Some(serde_json::json!({
                        "envoy_grpc": { "cluster_name": format!("driver_{team}") },
                        "timeout": SUSPEND_ANSWER_TIMEOUT,
                    })),
                    "{path}"
                );
            }
            // Every other call, the serving route's, and another spelling
            // of the call, which the driver answers as the call by the
            // route of the other calls, keeps the team's filter's 3 s.
            for path in [
                format!("/{agent}/_candidate/v1/_tenir/SUSPEND"),
                format!("/{agent}/_candidate/v1/_tenir/%73uspend"),
                format!("/{agent}/_tenir/suspend"),
                format!("/{agent}/_candidate/v1/_tenir/session"),
                format!("/{agent}/_candidate/v1/_tenir/suspendx"),
                format!("/{agent}/_candidate/v1/_tenir/suspend/x"),
                format!("/{agent}/_candidate/v1/_tenir"),
                format!("/{agent}/_candidate/v1/suspend"),
                format!("/{agent}/x"),
            ] {
                let route = pick(&routes, &path);
                assert_eq!(service(route, team), None, "{path}: {route}");
            }
        }
        // One route of each agent waits longer: its candidate sessions'
        // suspend.
        let longer = routes
            .iter()
            .filter(|r| {
                ["claims", "growth"]
                    .iter()
                    .any(|team| service(r, team).is_some())
            })
            .count();
        assert_eq!(longer, 3, "one for each agent");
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
            let mark = mark(route);
            assert!(mark.starts_with(&format!("{team}/")), "{mark}");
            assert_eq!(
                route["name"], mark,
                "the access log carries the route's name"
            );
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
        assert_eq!(asked, 3 * 5, "five routes of each agent ask its driver");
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
                ANSWER_METADATA_FILTER,
                MARK_AGENT_FILTER,
                DROP_FOREIGN_FILTER,
                DROP_LOCATION_FILTER,
                "envoy.filters.http.jwt_authn",
                "ext_authz_claims",
                "ext_authz_growth",
                MARK_FOREIGN_FILTER,
                TEAM_FILTER,
                "envoy.filters.http.router"
            ],
            "the caller's headers go, the router's service time is noted for the log, an agent's own answer is marked on a candidate route, a driver's redirect loses its location, the token is checked, the driver is asked, its answer is held to the team, then the router; an answer is marked before a driver adds to it, and loses the door's headers after"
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
                serde_json::json!([CLAIMS_NAMESPACE]),
                "the driver sees the token's claims"
            );
            assert_eq!(authz["grpc_service"]["timeout"], DRIVER_ANSWER_TIMEOUT);
            assert_eq!(
                authz["disallowed_headers"],
                serde_json::json!({ "patterns": [
                    { "exact": "authorization" },
                    { "exact": "proxy-authorization" },
                    { "exact": "cookie" },
                ] }),
                "the driver gets no credential of the caller's"
            );
            assert!(authz.get("allowed_headers").is_none());
        }
        // Neither the router nor the agent gets a caller's credentials for
        // the door, or its cookies.
        assert_eq!(
            resources(&config, "rds.yaml")[0]["request_headers_to_remove"],
            serde_json::json!(["authorization", "proxy-authorization", "cookie"])
        );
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
        let dropped = serde_json::json!([
            { "remove_on_match": { "key_matcher": { "prefix": "ate-" } } },
            { "remove_on_match": { "key_matcher": { "prefix": "x-envoy-" } } },
            { "remove_on_match": { "key_matcher": { "prefix": "tenir-door-" } } },
        ]);
        // Before a route is chosen: the early mutation of the connection
        // manager, which runs before any filter.
        let manager = manager(&config);
        let early = &manager["early_header_mutation_extensions"];
        assert_eq!(early.as_array().unwrap().len(), 1);
        assert_eq!(
            early[0]["typed_config"]["@type"],
            "type.googleapis.com/envoy.extensions.http.early_header_mutation.header_mutation.v3.HeaderMutation"
        );
        let mut early_dropped = dropped.as_array().unwrap().clone();
        early_dropped.push(serde_json::json!({ "remove": "x-request-id" }));
        for address in [
            "x-forwarded-for",
            "forwarded",
            "x-real-ip",
            "x-forwarded-host",
            "x-forwarded-port",
        ] {
            early_dropped.push(serde_json::json!({ "remove": address }));
        }
        // No cookie of the caller's reaches a driver or an agent.
        early_dropped.push(serde_json::json!({ "remove": "cookie" }));
        assert_eq!(
            early[0]["typed_config"]["mutations"],
            serde_json::json!(early_dropped)
        );
        // And again as the first filter, after what the connection manager
        // added itself, such as `x-envoy-external-address`.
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
            dropped
        );
        assert_eq!(
            strip["typed_config"]["mutations"]["query_parameter_mutations"],
            serde_json::json!([{ "remove": "access_token" }]),
            "a token in the query is dropped before the token filter reads the request"
        );
        // No cookie and no header of Envoy's passes the door in an answer:
        // the first filter is the last to see one, an agent's, a driver's or
        // a refusal of a filter after it.
        assert_eq!(
            strip["typed_config"]["mutations"]["response_mutations"],
            serde_json::json!([
                { "remove": "set-cookie" },
                { "remove_on_match": { "key_matcher": { "prefix": "x-envoy-" } } },
            ])
        );
        assert_eq!(
            named(&filters, "envoy.filters.http.router")["typed_config"]["suppress_envoy_headers"],
            true,
            "the router adds no x-envoy-* header of its own"
        );
        // Only a driver's answer sets the target: nothing in the door's
        // files writes it, and no header carries the route's mark.
        let rds = &config.files["rds.yaml"];
        assert!(!rds.contains("tenir-door-route"), "{rds}");
        assert!(
            !rds.contains("key: ate-target-actor"),
            "no route sets the target"
        );
        // The routes write no x-envoy-* header; the candidate route's mark
        // of an agent's own answer reads the router's service time, and that
        // alone.
        assert!(
            !rds.replace("%RESP(x-envoy-upstream-service-time)%", "")
                .contains("x-envoy"),
            "{rds}"
        );
        let lds = &config.files["lds.yaml"];
        assert!(!lds.contains("x-envoy-original-path"), "{lds}");
        assert!(
            !lds.contains("header_filter"),
            "no access log is decided by a header: {lds}"
        );
    }

    #[test]
    fn the_door_is_the_edge() {
        let config = config(&two(), "ate-system", DEFAULT_ISSUER);
        let manager = manager(&config);
        assert_eq!(manager["use_remote_address"], true);
        assert_eq!(manager["xff_num_trusted_hops"], 0);
        assert_eq!(
            manager["internal_address_config"],
            serde_json::json!({ "unix_sockets": false, "cidr_ranges": [{ "address_prefix": "255.255.255.255", "prefix_len": 32 }] }),
            "no caller's address is internal"
        );
        assert_eq!(manager["generate_request_id"], true);
        assert_eq!(manager["preserve_external_request_id"], false);
        assert_eq!(
            manager["common_http_protocol_options"]["headers_with_underscores_action"],
            "REJECT_REQUEST"
        );
        // The router and the agent get the door's own name, not the
        // caller's host.
        for route in route_list(&config)
            .iter()
            .filter(|r| r.get("route").is_some())
        {
            assert_eq!(route["route"]["host_rewrite_literal"], HOST, "{route}");
        }
    }

    #[test]
    fn a_driver_s_answer_may_set_the_target_and_nothing_else() {
        let config = config(&two(), "ate-system", DEFAULT_ISSUER);
        let filters = http_filters(&config);
        for team in ["claims", "growth"] {
            let authz = &named(&filters, &format!("ext_authz_{team}"))["typed_config"];
            assert_eq!(authz["validate_mutations"], true);
            let rules = &authz["decoder_header_mutation_rules"];
            assert_eq!(
                *rules,
                serde_json::json!({
                    "allow_expression": { "regex": "ate-target-actor" },
                    "disallow_all": true,
                    "disallow_is_error": true,
                }),
                "the target alone; any other header refuses the request"
            );
            // Envoy matches the whole name.
            let allowed = full(rules["allow_expression"]["regex"].as_str().unwrap());
            assert!(allowed.is_match(TARGET_HEADER));
            for other in [
                "tenir-door-route",
                "tenir-door-status",
                "x-envoy-original-path",
                ":authority",
                "host",
                "ate-target-actor-2",
                "xate-target-actor",
            ] {
                assert!(!allowed.is_match(other), "{other}");
            }
        }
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
            assert_eq!(
                providers[provider]["forward"], false,
                "the token is removed once it is verified"
            );
            assert_eq!(
                providers[provider]["from_headers"],
                serde_json::json!([{ "name": "Authorization", "value_prefix": "Bearer " }]),
                "one place a token is read; not the query"
            );
            assert!(providers[provider].get("from_params").is_none());
            assert!(providers[provider].get("from_cookies").is_none());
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
                    let address = &e["endpoint"]["address"];
                    address["socket_address"]["address"]
                        .as_str()
                        .or_else(|| address["pipe"]["path"].as_str())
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
                "--path",
                "/k8s/jwks",
                "--jwks-url",
                "https://kubernetes.default.svc/openid/v1/jwks",
                "--discovery-url",
                "https://kubernetes.default.svc/.well-known/openid-configuration",
                "--every",
                "60s",
                "--keep",
                "600s",
                "--max-bytes",
                "65536",
                "--issuer",
                DEFAULT_ISSUER
            ]
        );
        // The arguments say what the constants say.
        let arg = |flag: &str| {
            let at = KEY_RELAY.iter().position(|a| *a == flag).unwrap();
            KEY_RELAY[at + 1]
        };
        assert_eq!(arg("--listen"), format!("127.0.0.1:{KEY_RELAY_PORT}"));
        assert_eq!(arg("--path"), KEY_RELAY_PATH);
        assert_eq!(arg("--every"), format!("{KEY_RELAY_EVERY_SECONDS}s"));
        assert_eq!(arg("--keep"), format!("{KEY_RELAY_KEEP_SECONDS}s"));
        assert_eq!(KEY_RELAY_KEEP_SECONDS, 10 * 60, "10 minutes at most");
        assert_eq!(arg("--max-bytes"), KEY_RELAY_MAX_BYTES.to_string());
        assert_eq!(KEY_RELAY_MAX_BYTES, 64 * 1024, "64 KiB");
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
    fn the_door_asks_every_replica_of_a_driver_whether_it_leads_and_asks_the_leader_alone() {
        // The driver's side answers for this name; a door and drivers of
        // two releases meet while a release rolls, so it never changes.
        assert_eq!(DRIVER_HEALTH_SERVICE, "tenir.session_driver.v1.Leader");
        let config = config(&two(), "ate-system", DEFAULT_ISSUER);
        let clusters = resources(&config, "cds.yaml");
        for team in ["claims", "growth"] {
            let host = format!("session-driver.tenir-runs-{team}.svc");
            let driver = named(&clusters, &format!("driver_{team}"));
            assert!(
                driver.get("type").is_none() && driver.get("dns_refresh_rate").is_none(),
                "the DNS cluster extension, not the cluster's deprecated fields"
            );
            assert_eq!(
                driver["cluster_type"],
                serde_json::json!({
                    "name": "envoy.clusters.dns",
                    "typed_config": {
                        "@type": "type.googleapis.com/envoy.extensions.clusters.dns.v3.DnsCluster",
                        "dns_refresh_rate": DRIVER_DNS_REFRESH,
                        "all_addresses_in_single_endpoint": false,
                    },
                }),
                "each address of the headless Service is a host, read again every 2 s"
            );
            assert_eq!(DRIVER_DNS_REFRESH, "2s");
            assert_eq!(
                driver["typed_extension_protocol_options"]["envoy.extensions.upstreams.http.v3.HttpProtocolOptions"]
                    ["explicit_http_config"]["http2_protocol_options"],
                serde_json::json!({ "connection_keepalive": {
                    "interval": DRIVER_KEEPALIVE_INTERVAL,
                    "timeout": DRIVER_KEEPALIVE_TIMEOUT,
                } }),
                "a dead peer's connections close within seconds"
            );
            // A ping every 3 s, up to 15 % later, and 2 s for its answer.
            assert_eq!(
                millis(DRIVER_KEEPALIVE_INTERVAL) * 115 / 100 + millis(DRIVER_KEEPALIVE_TIMEOUT),
                5450
            );
            let checks = driver["health_checks"].as_array().unwrap();
            assert_eq!(checks.len(), 1);
            let check = &checks[0];
            for field in [
                "interval",
                "no_traffic_interval",
                "no_traffic_healthy_interval",
                "unhealthy_interval",
            ] {
                assert_eq!(
                    check[field], DRIVER_HEALTH_INTERVAL,
                    "{field}: every second, with traffic or without"
                );
            }
            assert_eq!(DRIVER_HEALTH_INTERVAL, "1s");
            assert_eq!(check["timeout"], DRIVER_HEALTH_TIMEOUT);
            assert_eq!(DRIVER_HEALTH_TIMEOUT, "0.5s");
            // The longest the door goes on using a replica after it last
            // worked out SERVING, one interval and two timeouts, is the lead
            // with which the driver stops serving before it stops acting.
            assert_eq!(
                millis(DRIVER_HEALTH_INTERVAL) + 2 * millis(DRIVER_HEALTH_TIMEOUT),
                DRIVER_SERVE_LEAD_MS
            );
            assert_eq!(check["healthy_threshold"], 1, "used after one SERVING");
            assert_eq!(
                check["unhealthy_threshold"], 1,
                "dropped after one other answer, or none"
            );
            assert_eq!(
                check["grpc_health_check"],
                serde_json::json!({ "service_name": DRIVER_HEALTH_SERVICE, "authority": host }),
                "gRPC's health protocol, for the leader's service"
            );
            assert_eq!(
                check["tls_options"]["alpn_protocols"],
                serde_json::json!(["h2"])
            );
            assert!(
                check.get("transport_socket_match_criteria").is_none()
                    && driver.get("transport_socket_matches").is_none(),
                "the checks go over the cluster's own TLS, to the driver's own port"
            );
            assert!(
                check.get("http_health_check").is_none() && check.get("tcp_health_check").is_none()
            );
            let lb = &driver["common_lb_config"];
            assert_eq!(
                lb["healthy_panic_threshold"]["value"], 0.0,
                "no panic mode: never a question to a replica that does not lead"
            );
            assert_eq!(lb["ignore_new_hosts_until_first_hc"], true);
            assert_eq!(
                lb["update_merge_window"], "0s",
                "a new leader is used at its first SERVING, not a second later"
            );
            // The rest is the driver's cluster as before: its one port, its
            // exact name, the door's certificate.
            assert_eq!(driver["transport_socket"]["typed_config"]["sni"], host);
        }
        // No other cluster is checked: what a platform with tasks alone
        // reaches is as it was.
        for cluster in &clusters {
            let name = cluster["name"].as_str().unwrap();
            if !name.starts_with("driver_") {
                assert!(cluster.get("health_checks").is_none(), "{name}");
                assert!(cluster.get("common_lb_config").is_none(), "{name}");
            }
        }
        // With no replica that leads, the request is refused as when no
        // driver answers.
        for filter in http_filters(&config) {
            if filter["name"].as_str().unwrap().starts_with("ext_authz_") {
                assert_eq!(
                    filter["typed_config"]["status_on_error"]["code"],
                    "ServiceUnavailable"
                );
                assert_eq!(filter["typed_config"]["failure_mode_allow"], false);
            }
        }
    }

    #[test]
    fn a_driver_s_redirect_becomes_a_refusal_without_location_and_an_agent_s_stays_as_it_was() {
        let config = config(&two(), "ate-system", DEFAULT_ISSUER);
        let mappers = manager(&config)["local_reply_config"]["mappers"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(
            mappers.len(),
            4,
            "a driver's redirect, no driver's answer, a driver's other refusals, a full team's budget, and every other local reply as it was"
        );
        let mapper = &mappers[0];
        assert_eq!(
            mapper["filter"],
            serde_json::json!({ "and_filter": { "filters": [
                { "response_flag_filter": { "flags": ["UAEX"] } },
                { "status_code_filter": { "comparison": { "op": "GE",
                    "value": { "default_value": 300, "runtime_key": "door.driver_redirect.lowest" } } } },
                { "status_code_filter": { "comparison": { "op": "LE",
                    "value": { "default_value": 399, "runtime_key": "door.driver_redirect.highest" } } } },
            ] } }),
            "the authorisation filter's own refusals, with a redirect's status, and no answer of an agent's"
        );
        assert_eq!(mapper["status_code"], 403);
        assert_eq!(
            mapper["headers_to_add"][0]["header"],
            serde_json::json!({ "key": DRIVER_REDIRECT_MARK, "value": "driver" })
        );
        assert!(mapper.get("body").is_none(), "the driver's body stays");
        let filters = http_filters(&config);
        let drop = named(&filters, DROP_LOCATION_FILTER);
        assert_eq!(
            drop["typed_config"]["extension_config"]["typed_config"]["mutations"],
            serde_json::json!({ "response_mutations": [
                { "remove": "location" },
                { "remove": DRIVER_REDIRECT_MARK },
            ] })
        );
        let matcher = &drop["typed_config"]["xds_matcher"]["matcher_list"]["matchers"][0];
        assert_eq!(
            matcher["predicate"]["not_matcher"]["single_predicate"]["input"]["typed_config"]["header_name"],
            DRIVER_REDIRECT_MARK,
            "skipped on every answer without the mark"
        );
        assert!(
            matcher["on_match"]["action"]["typed_config"]["@type"]
                .as_str()
                .unwrap()
                .ends_with("SkipFilter")
        );
        // The mark is the door's: a caller cannot send it to a driver or an
        // agent.
        assert!(DRIVER_REDIRECT_MARK.starts_with("tenir-door-"));
        assert!(CALLER_PREFIXES.contains(&"tenir-door-"));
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
                serde_json::json!({ "extension_filter": {
                    "name": "envoy.access_loggers.extension_filters.cel",
                    "typed_config": {
                        "@type": "type.googleapis.com/envoy.extensions.access_loggers.filters.cel.v3.ExpressionFilter",
                        "expression": format!("xds.route_metadata.filter_metadata['tenir.door']['team'] == '{team}'"),
                    },
                } }),
                "decided by the route's own metadata, which no request and no driver can change"
            );
            assert_eq!(
                log["typed_config"]["additional_request_headers_to_log"],
                serde_json::json!(["tenir-session", "ate-target-actor"])
            );
        }
        // Every route that asks a team's driver carries that team; no other
        // route carries a team, so its requests are logged to no driver.
        for route in all_routes(&config) {
            let per = route["typed_per_filter_config"].as_object().unwrap();
            let asked: Vec<&str> = per
                .keys()
                .filter_map(|k| k.strip_prefix("ext_authz_"))
                .collect();
            let team = route["metadata"]["filter_metadata"][ROUTE_METADATA]["team"].as_str();
            match asked.as_slice() {
                [asked] => {
                    assert_eq!(team, Some(*asked), "{route}");
                    let kind = route["metadata"]["filter_metadata"][ROUTE_METADATA]["route"]
                        .as_str()
                        .unwrap();
                    let mark = mark(&route);
                    assert_eq!(route["name"], mark);
                    assert_eq!(
                        kind == "candidate",
                        mark.ends_with("/_candidate"),
                        "{route}"
                    );
                }
                [] => assert!(route.get("metadata").is_none(), "{route}"),
                _ => panic!("{route}"),
            }
        }
    }

    #[test]
    fn the_ready_listener_answers_from_envoy_and_reaches_nothing() {
        let config = config(&two(), "ate-system", DEFAULT_ISSUER);
        let listeners = resources(&config, "lds.yaml");
        let ready = named(&listeners, "ready");
        assert_eq!(
            ready["address"]["socket_address"]["port_value"],
            u64::from(READY_PORT)
        );
        assert!(
            ready["filter_chains"][0].get("transport_socket").is_none(),
            "the kubelet probes over plain HTTP"
        );
        let manager = &ready["filter_chains"][0]["filters"][0]["typed_config"];
        let routes = manager["route_config"]["virtual_hosts"][0]["routes"]
            .as_array()
            .unwrap();
        assert!(
            routes.iter().all(|r| r.get("route").is_none()),
            "{routes:?}"
        );
        assert_eq!(routes[0]["match"]["path"], READY_PATH);
        assert_eq!(routes[0]["direct_response"]["status"], 200);
        assert!(manager.get("rds").is_none());
    }

    #[test]
    fn the_status_listener_answers_the_routes_version_and_each_issuer_s_keys() {
        let config = config(&two(), "ate-system", DEFAULT_ISSUER);
        let version = config.routes_version.clone();
        assert_eq!(version.len(), 64);
        assert_eq!(config.files[ROUTES_VERSION_KEY], format!("{version}\n"));
        let listeners = resources(&config, "lds.yaml");
        let status = named(&listeners, "status");
        assert_eq!(
            status["address"]["socket_address"]["port_value"],
            u64::from(STATUS_PORT)
        );
        let manager = &status["filter_chains"][0]["filters"][0]["typed_config"];
        // The listeners' mark: the version, on every request of the status
        // listener.
        assert_eq!(
            manager["early_header_mutation_extensions"][0]["typed_config"]["mutations"],
            serde_json::json!([{ "append": {
                "header": { "key": "tenir-door-status", "value": version },
                "append_action": "OVERWRITE_IF_EXISTS_OR_ADD",
            } }])
        );
        assert_eq!(
            manager["rds"]["route_config_name"], "door_routes",
            "the routes file itself, so its version is what Envoy loaded"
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
        let routes = status_list(&config);
        assert_eq!(routes.len(), 5);
        // The routes' mark: a route for this version, which takes the
        // listeners' mark of this version alone, to the clusters' mark.
        let at = format!("/routes/{version}");
        let held = pick(&routes, &at);
        assert_eq!(
            held["match"]["headers"],
            serde_json::json!([{ "name": "tenir-door-status", "string_match": { "exact": version } }])
        );
        assert_eq!(held["route"]["cluster"], format!("routes-{version}"));
        assert_eq!(held["route"]["prefix_rewrite"], READY_PATH);
        // The clusters' mark reaches the readiness listener, which answers
        // from Envoy itself.
        let clusters = resources(&config, "cds.yaml");
        let marked = named(&clusters, &format!("routes-{version}"));
        assert_eq!(
            marked["load_assignment"]["endpoints"][0]["lb_endpoints"][0]["endpoint"]["address"]["socket_address"],
            serde_json::json!({ "address": "127.0.0.1", "port_value": READY_PORT })
        );
        // Each file holds its mark of this version, and of no other, and
        // carries the version as its own, which Envoy's readout of the file
        // takes once it applied all of it.
        for name in ["lds.yaml", "cds.yaml", "rds.yaml"] {
            assert!(config.files[name].contains(&version), "{name}");
            assert_eq!(file(&config, name)["version_info"], version, "{name}");
        }
        // The versions Envoy applied whole: one exact path, a GET with no
        // query, to one fixed path of Envoy's admin interface, on its socket.
        let loaded = pick(&routes, STATUS_LOADED);
        assert_eq!(
            loaded["match"],
            serde_json::json!({
                "path": "/loaded",
                "headers": [
                    { "name": "tenir-door-status", "present_match": true },
                    { "name": ":path", "string_match": { "exact": "/loaded" } },
                    { "name": ":method", "string_match": { "exact": "GET" } },
                ],
            })
        );
        assert_eq!(loaded["route"]["cluster"], "admin");
        assert_eq!(
            loaded["route"]["prefix_rewrite"],
            "/stats?filter=ds.version_text"
        );
        let admin = named(&clusters, "admin");
        assert_eq!(
            admin["load_assignment"]["endpoints"][0]["lb_endpoints"][0]["endpoint"]["address"],
            serde_json::json!({ "pipe": { "path": ADMIN_SOCKET } })
        );
        assert_eq!(
            all_routes(&config)
                .iter()
                .filter(|r| r["route"]["cluster"] == "admin")
                .count(),
            1,
            "one route reaches the admin interface"
        );
        assert_eq!(
            pick(&routes, "/routes/0000")["direct_response"]["status"],
            404
        );
        let to: Vec<(&str, &str)> = routes
            .iter()
            .filter(|r| r.get("route").is_some())
            .map(|r| {
                (
                    r["match"]["path"].as_str().unwrap(),
                    r["route"]["cluster"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            to,
            [
                (at.as_str(), format!("routes-{version}").as_str()),
                (STATUS_LOADED, "admin"),
                (STATUS_POD_KEYS, "key_relay"),
                (STATUS_ACTOR_KEYS, "idp")
            ],
            "the status listener reaches its own readiness, the versions Envoy applied and the two key fetches, and nothing else"
        );
        assert_eq!(
            pick(&routes, "/growth/release-helper/x")["direct_response"]["status"],
            404,
            "no agent through the status listener"
        );
        // Every status route comes before every agent's, and the door's own
        // listener drops the header before a route is chosen.
        let all = all_routes(&config);
        assert!(all[..5].iter().all(|r| r["match"].get("headers").is_some()));
        assert!(all[5..].iter().all(|r| r["match"].get("headers").is_none()));
        // Another agent, another version; another issuer, too.
        let mut more = two();
        more.push(agent("growth", "third-agent", 30, &[]));
        let other = super::config(&more, "ate-system", DEFAULT_ISSUER);
        assert_ne!(version, other.routes_version);
        // The door's own listener does not carry the version: an agent added
        // to a team that has one drains no connection of the door.
        assert_eq!(
            named(&listeners, "door"),
            named(&resources(&other, "lds.yaml"), "door"),
            "an agent added changes no listener but the status listener"
        );
        assert_ne!(
            version,
            super::config(&two(), "ate-system", "https://other.example").routes_version,
            "a listener's change is a new version"
        );
        assert_ne!(
            version,
            super::config(&two(), "ate-other", DEFAULT_ISSUER).routes_version,
            "so is a cluster's"
        );
    }

    #[test]
    fn the_relay_runs_tenir_s_own_image_as_the_keeper_does() {
        let packs = Index::builtin().unwrap();
        let text = |t: &str| Parameter::Text(t.to_owned());
        let mut platform: Platform = serde_saphyr::from_str(
            "kind: Platform\nversion: v1alpha1\ncluster: lab\nrelease: 0.8.2\ncomponents: []\n",
        )
        .unwrap();
        let release = packs
            .get("tenir")
            .unwrap()
            .pin
            .version()
            .trim_start_matches('v')
            .to_owned();
        assert_eq!(
            tenir_image(&platform, &packs),
            format!("ghcr.io/tenir-dev/tenir:{release}"),
            "without a tenir component: the release whose packs render"
        );
        let mut tenir: tenir_record::platform::Component =
            serde_saphyr::from_str("name: tenir\npack: tenir\nversion: v0.9.0\nreason: x\n")
                .unwrap();
        platform.components.push(tenir.clone());
        assert_eq!(
            tenir_image(&platform, &packs),
            "ghcr.io/tenir-dev/tenir:0.9.0"
        );
        let image = format!("ghcr.io/tenir-dev/tenir:0.9.0@sha256:{}", "a".repeat(64));
        tenir.parameters.insert("image".into(), text(&image));
        platform.components[0] = tenir;
        assert_eq!(
            tenir_image(&platform, &packs),
            image,
            "the keeper's own image"
        );
    }

    /// A team's cluster towards the router: the router's one address, the
    /// door's pod certificate, and the router's exact name, as the one shared
    /// cluster had them, so that the router admits the door as before.
    fn the_router_s_endpoint_and_identity(router: &Value) {
        let endpoint = &router["load_assignment"]["endpoints"][0]["lb_endpoints"][0]["endpoint"]["address"]
            ["socket_address"];
        assert_eq!(endpoint["address"], "atenet-router.ate-system.svc");
        assert_eq!(endpoint["port_value"], 443);
        assert_eq!(router["type"], "STRICT_DNS");
        let tls = &router["transport_socket"]["typed_config"];
        assert_eq!(tls["sni"], "atenet-router.ate-system.svc");
        let tls = &tls["common_tls_context"];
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
        assert_eq!(
            router["typed_extension_protocol_options"]["envoy.extensions.upstreams.http.v3.HttpProtocolOptions"]
                ["explicit_http_config"],
            serde_json::json!({ "http_protocol_options": {} }),
            "HTTP/1.1, one request on a connection at a time"
        );
    }

    #[test]
    fn a_team_s_budget_is_eight_requests_for_each_session_that_may_run_within_a_floor_and_a_ceiling()
     {
        let sized = |at_once: u32, sessions_max: u32| Agent {
            at_once,
            sessions_max,
            ..agent("growth", "release-helper", 60, &[])
        };
        // 8 × min(atOnce, sessions.max), summed over the team's agents.
        assert_eq!(team_budget(&[sized(10, 100)]), 80);
        assert_eq!(team_budget(&[sized(10, 100), sized(6, 100)]), 128);
        assert_eq!(
            team_budget(&[sized(20, 5)]),
            40,
            "no more sessions run than exist"
        );
        // A small team gets the floor, a large one the ceiling.
        assert_eq!(team_budget(&[sized(1, 100)]), TEAM_BUDGET_FLOOR);
        assert_eq!(team_budget(&[sized(1000, 1000)]), TEAM_BUDGET_CEILING);
        assert_eq!(
            team_budget(&[sized(u32::MAX, u32::MAX), sized(u32::MAX, u32::MAX)]),
            TEAM_BUDGET_CEILING
        );
        assert_eq!(team_budget(&[]), TEAM_BUDGET_FLOOR);
    }

    /// The door notes for its access log whether an answer carried Agent
    /// Substrate's router's `x-envoy-upstream-service-time`, and nothing
    /// else: the filter that does sits right after the first, so it sees
    /// the answer before that one drops every `x-envoy-*` header, removes
    /// nothing, and writes only into the door's own namespace.
    #[test]
    fn the_door_notes_the_router_s_service_time_for_its_log_and_keeps_it_from_callers() {
        let config = config(&two(), "ate-system", DEFAULT_ISSUER);
        let filters = http_filters(&config);
        assert_eq!(filters[0]["name"], STRIP_FILTER);
        assert_eq!(filters[1]["name"], ANSWER_METADATA_FILTER);
        assert_eq!(
            filters[1]["typed_config"],
            serde_json::json!({
                "@type": "type.googleapis.com/envoy.extensions.filters.http.header_to_metadata.v3.Config",
                "response_rules": [{
                    "header": "x-envoy-upstream-service-time",
                    "on_header_present": {
                        "metadata_namespace": "tenir.door.answer",
                        "key": "upstream_service_time",
                        "type": "STRING",
                    },
                    "remove": false,
                }],
            })
        );
        assert!("x-envoy-upstream-service-time".starts_with(ENVOY_PREFIX));
    }

    /// On a candidate route alone, the door marks an answer that carried
    /// Agent Substrate's router's `x-envoy-upstream-service-time` as the
    /// agent's own: the filter is off in the chain, sits after the first two,
    /// so it sees the router's header before the first drops it, and before
    /// the filter that drops every `tenir-door-*` header an agent or a driver
    /// set, so it sees the answer after them; only the candidate route that
    /// passes on to the router turns it on, and a serving route, a closed
    /// route and the candidate's own reserved path do not.
    #[test]
    fn the_door_marks_an_agent_s_own_answer_on_a_candidate_route_alone() {
        let config = config(&two(), "ate-system", DEFAULT_ISSUER);
        let filters = http_filters(&config);
        assert_eq!(filters[2]["name"], MARK_AGENT_FILTER);
        assert_eq!(filters[3]["name"], DROP_FOREIGN_FILTER);
        assert_eq!(filters[2]["disabled"], true);
        assert!(filters[2]["typed_config"].get("mutations").is_none());
        assert!(AGENT_ANSWER_HEADER.starts_with(DOOR_PREFIX));
        let on = |route: &Value| {
            route["typed_per_filter_config"]
                .get(MARK_AGENT_FILTER)
                .is_some_and(|c| {
                    c["mutations"]["response_mutations"]
                        == serde_json::json!([{ "append": {
                            "header": {
                                "key": "tenir-door-agent",
                                "value": "%RESP(x-envoy-upstream-service-time)%",
                            },
                            "append_action": "OVERWRITE_IF_EXISTS_OR_ADD",
                            "keep_empty_value": false,
                        } }])
                })
        };
        let routes = all_routes(&config);
        let marked: Vec<&Value> = routes.iter().filter(|r| on(r)).collect();
        // One for each agent: the candidate route that goes to the router.
        assert_eq!(marked.len(), two().len(), "{marked:#?}");
        for route in &marked {
            assert!(
                route["name"].as_str().unwrap().ends_with(CANDIDATE),
                "{route:#?}"
            );
            assert!(route.get("route").is_some(), "{route:#?}");
            assert!(route.get("direct_response").is_none(), "{route:#?}");
        }
        for route in routes.iter().filter(|r| !on(r)) {
            assert!(
                route["typed_per_filter_config"]
                    .get(MARK_AGENT_FILTER)
                    .is_none(),
                "{route:#?}"
            );
        }
    }

    #[test]
    fn each_team_s_requests_go_to_the_router_on_a_budget_of_its_own() {
        let mut agents = two();
        agents[1].at_once = 10;
        let config = config(&agents, "ate-system", DEFAULT_ISSUER);
        let clusters = resources(&config, "cds.yaml");
        for (team, budget) in [("claims", 32), ("growth", 8 * 10 + 8 * 4)] {
            let cluster = named(&clusters, &format!("router_{team}"));
            assert_eq!(
                cluster["circuit_breakers"],
                serde_json::json!({ "thresholds": [{
                    "priority": "DEFAULT",
                    "max_connections": 2 * WORKERS * budget,
                    "max_pending_requests": budget,
                    "max_requests": budget,
                    "max_retries": 0,
                    "track_remaining": true,
                }] }),
                "{team}: the connections never bind, on either worker"
            );
            assert_eq!(cluster["per_connection_buffer_limit_bytes"], 32768);
            assert_eq!(
                cluster["typed_extension_protocol_options"]["envoy.extensions.upstreams.http.v3.HttpProtocolOptions"]
                    ["common_http_protocol_options"],
                serde_json::json!({ "idle_timeout": "10s" }),
                "{team}: an idle connection to the router is not held for an hour"
            );
        }
        assert_eq!(WORKERS, 2);
        assert_eq!(router_connections(32), 128);
        assert_eq!(router_connections(TEAM_BUDGET_CEILING), 4096);
        // Every route of a team's agents, the candidate's too, goes to the
        // team's own cluster, and no route retries.
        for route in all_routes(&config) {
            let Some(to) = route.get("route") else {
                continue;
            };
            let cluster = to["cluster"].as_str().unwrap();
            if !cluster.starts_with("router_") {
                continue;
            }
            let team = route["metadata"]["filter_metadata"][ROUTE_METADATA]["team"]
                .as_str()
                .unwrap();
            assert_eq!(cluster, format!("router_{team}"), "{route}");
            assert!(to.get("retry_policy").is_none(), "{route}");
        }
        // A request refused at a full budget gets the door's own 503, with
        // a sentence of its own.
        let mappers = manager(&config)["local_reply_config"]["mappers"].clone();
        assert_eq!(
            mappers[3],
            serde_json::json!({
                "filter": { "response_flag_filter": { "flags": ["UO"] } },
                "body": { "inline_string": TEAM_FULL_BODY },
                "headers_to_add": [
                    { "header": { "key": "tenir-door-refusal", "value": "team-full" },
                      "append_action": "OVERWRITE_IF_EXISTS_OR_ADD" },
                    { "header": { "key": "retry-after", "value": "1" },
                      "append_action": "OVERWRITE_IF_EXISTS_OR_ADD" },
                ],
            })
        );
        // A caller cannot send the refusal's header on, and the door keeps
        // it in its own answer: the filter that removes Envoy's headers
        // from every answer leaves it.
        assert!(REFUSAL_HEADER.starts_with(DOOR_PREFIX));
        assert!(FOREIGN_MARK.starts_with(DOOR_PREFIX));
        assert!(CALLER_PREFIXES.contains(&DOOR_PREFIX));
        let filters = http_filters(&config);
        let strip = &filters[0];
        assert_eq!(strip["name"], STRIP_FILTER);
        for removal in strip["typed_config"]["mutations"]["response_mutations"]
            .as_array()
            .unwrap()
        {
            let prefix = removal["remove_on_match"]["key_matcher"]["prefix"]
                .as_str()
                .unwrap_or("");
            let name = removal["remove"].as_str().unwrap_or("");
            assert!(
                !REFUSAL_HEADER.starts_with(prefix) || prefix.is_empty(),
                "{removal}"
            );
            assert_ne!(name, REFUSAL_HEADER);
        }
        // No agent can forge it: each team's cluster towards the router
        // drops every header of the door's from the agent's answer, among
        // its upstream filters, which see the agent's answers and not the
        // door's own refusal. It drops `Tenir-Session-Restored` there too:
        // the driver's, which the authorisation filter adds after, is the
        // only one a caller reads.
        for team in ["claims", "growth"] {
            let cluster = named(&clusters, &format!("router_{team}"));
            assert_eq!(
                cluster["typed_extension_protocol_options"]["envoy.extensions.upstreams.http.v3.HttpProtocolOptions"]
                    ["http_filters"],
                serde_json::json!([
                    {
                        "name": AGENT_STRIP_FILTER,
                        "typed_config": {
                            "@type": "type.googleapis.com/envoy.extensions.filters.http.header_mutation.v3.HeaderMutation",
                            "mutations": { "response_mutations": [
                                { "remove_on_match": { "key_matcher": { "prefix": "tenir-door-" } } },
                                { "remove": "tenir-session-restored" },
                            ] },
                        },
                    },
                    {
                        "name": "envoy.filters.http.upstream_codec",
                        "typed_config": {
                            "@type": "type.googleapis.com/envoy.extensions.filters.http.upstream_codec.v3.UpstreamCodec",
                        },
                    },
                ]),
                "{team}"
            );
        }
        // No driver can forge it: every answer but the door's refusal is
        // marked before a driver adds to it, every refusal of a driver's
        // is marked too, and a marked answer loses every header of the
        // door's.
        let mark = named(&filters, MARK_FOREIGN_FILTER);
        assert_eq!(
            mark["typed_config"]["extension_config"]["typed_config"]["mutations"],
            serde_json::json!({ "response_mutations": [{ "append": {
                "header": { "key": FOREIGN_MARK, "value": "1" },
                "append_action": "OVERWRITE_IF_EXISTS_OR_ADD",
            } }] })
        );
        let skip = &mark["typed_config"]["xds_matcher"]["matcher_list"]["matchers"][0];
        let either = skip["predicate"]["or_matcher"]["predicate"]
            .as_array()
            .unwrap();
        let skipped: Vec<(&Value, &Value)> = either
            .iter()
            .map(|p| {
                (
                    &p["single_predicate"]["input"]["typed_config"]["header_name"],
                    &p["single_predicate"]["value_match"]["exact"],
                )
            })
            .collect();
        assert_eq!(
            skipped,
            [
                (
                    &serde_json::json!(REFUSAL_HEADER),
                    &serde_json::json!("team-full")
                ),
                (
                    &serde_json::json!(REFUSAL_HEADER),
                    &serde_json::json!("no-driver")
                ),
            ],
            "skipped on the door's own refusals alone"
        );
        let drop = named(&filters, DROP_FOREIGN_FILTER);
        assert_eq!(
            drop["typed_config"]["extension_config"]["typed_config"]["mutations"],
            serde_json::json!({ "response_mutations": [
                { "remove_on_match": { "key_matcher": { "prefix": "tenir-door-" } } },
            ] })
        );
        let skip = &drop["typed_config"]["xds_matcher"]["matcher_list"]["matchers"][0];
        assert_eq!(
            skip["predicate"]["not_matcher"]["single_predicate"]["input"]["typed_config"]["header_name"],
            FOREIGN_MARK,
            "skipped on an answer without the mark, whatever its value"
        );
        assert_eq!(
            skip["predicate"]["not_matcher"]["single_predicate"]["value_match"],
            serde_json::json!({ "safe_regex": { "google_re2": {}, "regex": ".*" } })
        );
        let position = |name: &str| filters.iter().position(|f| f["name"] == name).unwrap();
        for team in ["claims", "growth"] {
            let driver = position(&format!("ext_authz_{team}"));
            assert!(
                position(MARK_FOREIGN_FILTER) > driver,
                "marked before the driver adds"
            );
            assert!(
                position(DROP_FOREIGN_FILTER) < driver,
                "dropped after the driver adds"
            );
        }
        // The driver's mappers are first and match the flag of a driver's
        // answer alone, and each marks the refusal.
        assert_eq!(
            mappers[0]["filter"]["and_filter"]["filters"][0],
            serde_json::json!({ "response_flag_filter": { "flags": ["UAEX"] } })
        );
        assert_eq!(
            mappers[2],
            serde_json::json!({
                "filter": { "response_flag_filter": { "flags": ["UAEX"] } },
                "headers_to_add": [{ "header": { "key": FOREIGN_MARK, "value": "1" },
                    "append_action": "OVERWRITE_IF_EXISTS_OR_ADD" }],
            })
        );
        assert!(
            mappers[0]["headers_to_add"]
                .as_array()
                .unwrap()
                .iter()
                .any(|h| h["header"]["key"] == FOREIGN_MARK)
        );
        assert!(mappers[3].get("status_code").is_none(), "Envoy's own 503");
    }

    #[test]
    fn the_pod_s_stop_drains_the_agents_listener_alone_through_two_fixed_admin_paths() {
        let config = config(&two(), "ate-system", DEFAULT_ISSUER);
        let listeners = resources(&config, "lds.yaml");
        // The agents' listener is the one `inboundonly` drains.
        for listener in &listeners {
            let inbound = listener.get("traffic_direction") == Some(&serde_json::json!("INBOUND"));
            assert_eq!(inbound, listener["name"] == "door", "{}", listener["name"]);
        }
        let stop = named(&listeners, "stop");
        assert_eq!(
            stop["address"],
            serde_json::json!({ "socket_address": { "address": "127.0.0.1", "port_value": 8082 } }),
            "the pod's own containers alone"
        );
        let routes =
            stop["filter_chains"][0]["filters"][0]["typed_config"]["route_config"]["virtual_hosts"]
                [0]["routes"]
                .as_array()
                .unwrap();
        let to_admin: Vec<(String, String, String)> = routes
            .iter()
            .filter(|r| r["route"]["cluster"] == ADMIN_CLUSTER)
            .map(|r| {
                let headers = r["match"]["headers"].as_array().unwrap();
                let exact = |name: &str| {
                    headers.iter().find(|h| h["name"] == name).unwrap()["string_match"]["exact"]
                        .as_str()
                        .unwrap()
                        .to_owned()
                };
                assert_eq!(exact(":path"), r["match"]["path"], "no query");
                (
                    exact(":method"),
                    exact(":path"),
                    r["route"]["prefix_rewrite"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        assert_eq!(
            to_admin,
            [
                (
                    "POST".to_owned(),
                    "/drain".to_owned(),
                    "/drain_listeners?graceful&inboundonly".to_owned()
                ),
                (
                    "GET".to_owned(),
                    "/active".to_owned(),
                    "/stats?filter=http.door.downstream_rq_active".to_owned()
                ),
            ]
        );
        assert_eq!(routes.len(), 3, "and 404 for anything else");
        assert_eq!(routes[2]["direct_response"]["status"], 404);
        // The command speaks to that listener, and waits within its bounds.
        let command = stop_command();
        assert_eq!(command[..2], ["/bin/bash", "-c"]);
        assert!(command[2].contains(&format!("/dev/tcp/127.0.0.1/{STOP_PORT}")));
        const { assert!(STOP_GRACE_SECONDS > STOP_MOST_SECONDS) };
    }

    #[test]
    fn the_door_answers_as_the_driver_would_when_the_driver_does_not_answer() {
        let config = config(&two(), "ate-system", DEFAULT_ISSUER);
        let mappers = manager(&config)["local_reply_config"]["mappers"].clone();
        // Before the mapper that marks a driver's refusals as foreign, which
        // would drop the door's header, and after the redirect's, which
        // matches no 503.
        let mapper = &mappers[1];
        assert_eq!(
            mapper["filter"]["and_filter"]["filters"][0],
            serde_json::json!({ "response_flag_filter": { "flags": ["UAEX"] } })
        );
        assert_eq!(
            mapper["filter"]["and_filter"]["filters"][1]["extension_filter"]["typed_config"]["expression"],
            "response.code_details == 'ext_authz_error'",
            "the authorisation filter's error alone, not a driver's refusal (ext_authz_denied)"
        );
        assert_eq!(mapper["status_code"], 503);
        assert_eq!(
            mapper["body_format_override"],
            serde_json::json!({
                "text_format_source": { "inline_string":
                    "this agent's session driver did not answer the door: try again later; this request's id is %REQ(X-REQUEST-ID)%\n" },
                "content_type": "text/plain; charset=utf-8",
            })
        );
        assert_eq!(
            mapper["headers_to_add"],
            serde_json::json!([
                { "header": { "key": "tenir-door-refusal", "value": "no-driver" },
                  "append_action": "OVERWRITE_IF_EXISTS_OR_ADD" },
                { "header": { "key": "retry-after", "value": "2" },
                  "append_action": "OVERWRITE_IF_EXISTS_OR_ADD" },
            ])
        );
        // The filter's error is the 503 the mapper takes.
        let lds = resources(&config, "lds.yaml");
        let door = named(&lds, "door");
        let filters = door["filter_chains"][0]["filters"][0]["typed_config"]["http_filters"]
            .as_array()
            .unwrap();
        for team in ["claims", "growth"] {
            let authz = filters
                .iter()
                .find(|f| f["name"] == format!("ext_authz_{team}"))
                .unwrap();
            assert_eq!(
                authz["typed_config"]["status_on_error"]["code"],
                "ServiceUnavailable"
            );
            assert_eq!(authz["typed_config"]["failure_mode_allow"], false);
        }
    }

    #[test]
    fn a_caller_s_connection_carries_a_bounded_number_of_requests_and_ends_when_it_stalls() {
        let config = config(&two(), "ate-system", DEFAULT_ISSUER);
        let door = named(&resources(&config, "lds.yaml"), "door").clone();
        assert_eq!(door["per_connection_buffer_limit_bytes"], 32768);
        assert_eq!(
            door["filter_chains"][0]["transport_socket_connect_timeout"],
            "5s"
        );
        let manager = manager(&config);
        assert_eq!(
            manager["http2_protocol_options"],
            serde_json::json!({
                "max_concurrent_streams": 100,
                "initial_stream_window_size": 65536,
                "initial_connection_window_size": 262144,
            })
        );
        assert_eq!(manager["request_headers_timeout"], "5s");
        assert_eq!(
            manager["common_http_protocol_options"]["idle_timeout"],
            "60s"
        );
        // What stays: a stream may wait for an agent's answer as long as the
        // longest answer time.
        assert_eq!(manager["stream_idle_timeout"], "300s");
        assert_eq!(
            manager["common_http_protocol_options"]["headers_with_underscores_action"],
            "REJECT_REQUEST"
        );
    }

    #[test]
    fn no_envoy_header_reaches_a_caller_whoever_set_it() {
        let config = config(&two(), "ate-system", DEFAULT_ISSUER);
        let filters = http_filters(&config);
        // The first filter sees every answer last: an agent's, a driver's,
        // and the door's own refusals.
        assert_eq!(filters[0]["name"], STRIP_FILTER);
        assert_eq!(
            filters[0]["typed_config"]["mutations"]["response_mutations"],
            serde_json::json!([
                { "remove": "set-cookie" },
                { "remove_on_match": { "key_matcher": { "prefix": "x-envoy-" } } },
            ])
        );
        assert!(CALLER_PREFIXES.contains(&ENVOY_PREFIX));
    }

    #[test]
    fn the_door_takes_a_bounded_number_of_connections_and_sheds_before_it_dies() {
        let config = config(&two(), "ate-system", DEFAULT_ISSUER);
        let bootstrap = file(&config, "bootstrap.yaml");
        let overload = &bootstrap["overload_manager"];
        assert_eq!(
            overload["resource_monitors"][0],
            serde_json::json!({
                "name": "envoy.resource_monitors.global_downstream_max_connections",
                "typed_config": {
                    "@type": "type.googleapis.com/envoy.extensions.resource_monitors.downstream_connections.v3.DownstreamConnectionsConfig",
                    "max_active_downstream_connections": 2048,
                },
            })
        );
        assert_eq!(
            overload["resource_monitors"][1]["name"],
            "envoy.resource_monitors.cgroup_memory"
        );
        let trigger = |list: &str, name: &str| -> f64 {
            let entry = overload[list]
                .as_array()
                .unwrap()
                .iter()
                .find(|a| a["name"] == name)
                .unwrap_or_else(|| panic!("no {name}"));
            assert_eq!(
                entry["triggers"][0]["name"],
                "envoy.resource_monitors.cgroup_memory"
            );
            entry["triggers"][0]["threshold"]["value"].as_f64().unwrap()
        };
        assert_eq!(
            trigger("actions", "envoy.overload_actions.shrink_heap"),
            0.90
        );
        assert_eq!(
            trigger("actions", "envoy.overload_actions.stop_accepting_requests"),
            0.95
        );
        assert_eq!(
            trigger(
                "loadshed_points",
                "envoy.load_shed_points.tcp_listener_accept"
            ),
            0.95
        );
        // The kubelet's probe, the keeper's checks, and the admin socket the
        // status listener reads, are answered at the cap and while the door
        // sheds; the agents' listener alone is refused.
        assert_eq!(bootstrap["admin"]["ignore_global_conn_limit"], true);
        let listeners = resources(&config, "lds.yaml");
        for name in ["ready", "status", "stop"] {
            let listener = named(&listeners, name);
            assert_eq!(listener["ignore_global_conn_limit"], true, "{name}");
            assert_eq!(listener["bypass_overload_manager"], true, "{name}");
        }
        let door = named(&listeners, "door");
        assert!(door.get("ignore_global_conn_limit").is_none());
        assert!(door.get("bypass_overload_manager").is_none());
    }

    #[test]
    fn the_router_is_called_over_mtls_with_the_door_s_pod_certificate() {
        let config = config(&two(), "ate-system", DEFAULT_ISSUER);
        let clusters = resources(&config, "cds.yaml");
        for team in ["claims", "growth"] {
            let router = named(&clusters, &format!("router_{team}"));
            the_router_s_endpoint_and_identity(router);
        }
        assert!(
            clusters.iter().all(|c| c["name"] != "router"),
            "no cluster shared by every team"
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
            bootstrap["admin"]["address"],
            serde_json::json!({ "pipe": { "path": ADMIN_SOCKET, "mode": 0o600 } }),
            "the admin interface is a socket that only Envoy's container mounts"
        );
        assert!(!config.files["bootstrap.yaml"].contains("9901"));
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
                    || [
                        READY_PATH,
                        STATUS_POD_KEYS,
                        STATUS_ACTOR_KEYS,
                        STATUS_LOADED,
                        STOP_DRAIN_PATH,
                        STOP_ACTIVE_PATH,
                    ]
                    .contains(&path.as_str())
                    || path.starts_with(STATUS_ROUTES),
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
            5 + 1 + 5,
            "five matches, one rewrite, five team checks"
        );
        for pattern in patterns {
            // RE2 compiles a literal character to one instruction and each
            // class, group or repetition here to a few: a pattern this long
            // stays below the limit the bootstrap sets, which CI's job
            // `door` shows Envoy takes for these names.
            assert!(pattern.len() < 300, "{pattern}");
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
                ANSWER_METADATA_FILTER,
                DROP_FOREIGN_FILTER,
                DROP_LOCATION_FILTER,
                "envoy.filters.http.jwt_authn",
                MARK_FOREIGN_FILTER,
                TEAM_FILTER,
                "envoy.filters.http.router"
            ]
        );
        let routes = route_list(&config);
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0]["direct_response"]["status"], 404);
        assert_eq!(
            status_list(&config).len(),
            5,
            "the status listener still answers"
        );
        let clusters = resources(&config, "cds.yaml");
        let names: Vec<&str> = clusters
            .iter()
            .map(|c| c["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "idp",
                "key_relay",
                "admin",
                format!("routes-{}", config.routes_version).as_str()
            ]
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
                "routes-version",
                "sds-client.yaml",
                "sds-serving.yaml"
            ]
        );
        for (name, text) in a.files.iter().filter(|(n, _)| n.ends_with(".yaml")) {
            assert!(text.ends_with('\n'), "{name}");
            let _: Value = serde_saphyr::from_str(text).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
        // A new agent changes the routes, of the listeners and the clusters
        // their marks of the version, and its team's budget, unless it
        // brings a team: the door's own listener and every other cluster
        // stay as they were, so Envoy replaces neither. Its team's cluster
        // towards the router changes in its thresholds alone.
        let mut more = two();
        more.push(agent("growth", "third-agent", 30, &[]));
        let c = config(&more, "ate-system", DEFAULT_ISSUER);
        assert_ne!(a.routes_version, c.routes_version);
        assert_ne!(a.files["rds.yaml"], c.files["rds.yaml"]);
        for (file, unmarked) in [("lds.yaml", "status"), ("cds.yaml", "routes-")] {
            let rest = |config: &Config| -> Vec<Value> {
                resources(config, file)
                    .into_iter()
                    .filter(|r| !r["name"].as_str().unwrap().starts_with(unmarked))
                    .filter(|r| r["name"] != "router_growth")
                    .collect()
            };
            assert_eq!(rest(&a), rest(&c), "{file}");
            assert_ne!(a.files[file], c.files[file], "{file} carries the version");
        }
        let growth = |config: &Config| {
            let mut cluster = named(&resources(config, "cds.yaml"), "router_growth").clone();
            let thresholds = cluster["circuit_breakers"]["thresholds"][0]["max_requests"].clone();
            cluster.as_object_mut().unwrap().remove("circuit_breakers");
            (cluster, thresholds)
        };
        assert_eq!(growth(&a).0, growth(&c).0);
        assert_eq!((growth(&a).1, growth(&c).1), (json!(64), json!(96)));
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
