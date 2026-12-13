// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The messages of the three services on the driver's port, written by hand
//! with the field numbers of Envoy's API (`envoy/service/auth/v3`,
//! `envoy/service/accesslog/v3`, `envoy/data/accesslog/v3`,
//! `envoy/config/core/v3`, `envoy/type/v3`, Apache License 2.0) and of
//! gRPC's health protocol (`grpc/health/v1/health.proto`, Apache License
//! 2.0), and the stubs `build.rs` generates for them.
//!
//! Only the fields the driver reads or writes are here. Protobuf skips a
//! field a message does not declare, so what Envoy sends beyond them costs
//! nothing, and what the driver sends is what it declares. The numbers were
//! taken from the generated code of `go-control-plane` v1.40.0, the module
//! the door's stand-ins in CI are built with, and CI's job `door` holds them:
//! the real Envoy asks this server there, and each field below is one its
//! cases read or answer with.
//!
//! | Message | Fields, by number |
//! | --- | --- |
//! | `CheckRequest` | `attributes` 1 |
//! | `AttributeContext` | `request` 4, `context_extensions` 10, `metadata_context` 11 |
//! | `AttributeContext.Request` | `http` 2 |
//! | `AttributeContext.HttpRequest` | `id` 1, `method` 2, `headers` 3, `path` 4 |
//! | `config.core.v3.Metadata` | `filter_metadata` 1 |
//! | `CheckResponse` | `status` 1, `denied_response` 2, `ok_response` 3 |
//! | `DeniedHttpResponse` | `status` 1, `headers` 2, `body` 3 |
//! | `OkHttpResponse` | `headers` 2, `response_headers_to_add` 6 |
//! | `config.core.v3.HeaderValueOption` | `header` 1, `append_action` 3 |
//! | `config.core.v3.HeaderValue` | `key` 1, `value` 2 |
//! | `type.v3.HttpStatus` | `code` 1 |
//! | `google.rpc.Status` | `code` 1, `message` 2 |
//! | `StreamAccessLogsMessage` | `identifier` 1, `http_logs` 2 |
//! | `StreamAccessLogsMessage.Identifier` | `log_name` 2 |
//! | `StreamAccessLogsMessage.HTTPAccessLogEntries` | `log_entry` 1 |
//! | `data.accesslog.v3.HTTPAccessLogEntry` | `common_properties` 1, `request` 3, `response` 4 |
//! | `data.accesslog.v3.AccessLogCommon` | `start_time` 5, `time_to_first_upstream_rx_byte` 9, `time_to_last_downstream_tx_byte` 12, `response_flags` 16, `metadata` 17, `upstream_transport_failure_reason` 18, `route_name` 19, `duration` 23 |
//! | `data.accesslog.v3.ResponseFlags` | the `bool` fields 2 to 9, 15 to 17, 19, 20, 23, 24, 26, 28 ([`ResponseFlags`]) |
//! | `data.accesslog.v3.HTTPRequestProperties` | `path` 5, `request_id` 9, `request_headers` 13 |
//! | `data.accesslog.v3.HTTPResponseProperties` | `response_code` 1 (`UInt32Value`), `response_body_bytes` 3, `response_code_details` 6 |
//! | `grpc.health.v1.HealthCheckRequest` | `service` 1 |
//! | `grpc.health.v1.HealthCheckResponse` | `status` 1 |

use std::collections::HashMap;

/// `envoy.service.auth.v3.CheckRequest`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct CheckRequest {
    #[prost(message, optional, tag = "1")]
    pub attributes: Option<AttributeContext>,
}

/// `envoy.service.auth.v3.AttributeContext`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct AttributeContext {
    #[prost(message, optional, tag = "4")]
    pub request: Option<Request>,
    /// What the route sets in `check_settings.context_extensions`: the door
    /// puts the route's mark under `route`.
    #[prost(map = "string, string", tag = "10")]
    pub context_extensions: HashMap<String, String>,
    /// The dynamic metadata the filter is told to send: the door sends the
    /// JWT filter's, which holds the verified claims.
    #[prost(message, optional, tag = "11")]
    pub metadata_context: Option<Metadata>,
}

/// `envoy.service.auth.v3.AttributeContext.Request`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Request {
    #[prost(message, optional, tag = "2")]
    pub http: Option<HttpRequest>,
}

/// `envoy.service.auth.v3.AttributeContext.HttpRequest`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct HttpRequest {
    /// The request's id, which is its `x-request-id`.
    #[prost(string, tag = "1")]
    pub id: String,
    #[prost(string, tag = "2")]
    pub method: String,
    /// The request's headers, names in lower case; a repeated header's values
    /// joined by commas.
    #[prost(map = "string, string", tag = "3")]
    pub headers: HashMap<String, String>,
    /// The request's path, with its query string.
    #[prost(string, tag = "4")]
    pub path: String,
}

/// `envoy.config.core.v3.Metadata`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Metadata {
    #[prost(map = "string, message", tag = "1")]
    pub filter_metadata: HashMap<String, prost_types::Struct>,
}

/// `envoy.service.auth.v3.CheckResponse`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct CheckResponse {
    #[prost(message, optional, tag = "1")]
    pub status: Option<RpcStatus>,
    #[prost(oneof = "HttpResponse", tags = "2, 3")]
    pub http_response: Option<HttpResponse>,
}

/// `CheckResponse.http_response`.
#[derive(Clone, PartialEq, prost::Oneof)]
pub enum HttpResponse {
    #[prost(message, tag = "2")]
    DeniedResponse(DeniedHttpResponse),
    #[prost(message, tag = "3")]
    OkResponse(OkHttpResponse),
}

/// `envoy.service.auth.v3.DeniedHttpResponse`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct DeniedHttpResponse {
    #[prost(message, optional, tag = "1")]
    pub status: Option<HttpStatus>,
    #[prost(message, repeated, tag = "2")]
    pub headers: Vec<HeaderValueOption>,
    #[prost(string, tag = "3")]
    pub body: String,
}

/// `envoy.service.auth.v3.OkHttpResponse`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct OkHttpResponse {
    /// The request headers to set. The door lets `ate-target-actor` alone
    /// through and refuses an answer that sets another.
    #[prost(message, repeated, tag = "2")]
    pub headers: Vec<HeaderValueOption>,
    /// The response headers to add to the agent's answer:
    /// `Tenir-Session-Restored` after a revert, and nothing else.
    #[prost(message, repeated, tag = "6")]
    pub response_headers_to_add: Vec<HeaderValueOption>,
}

/// `envoy.config.core.v3.HeaderValueOption`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct HeaderValueOption {
    #[prost(message, optional, tag = "1")]
    pub header: Option<HeaderValue>,
    /// `HeaderAppendAction`: [`OVERWRITE_IF_EXISTS_OR_ADD`].
    #[prost(int32, tag = "3")]
    pub append_action: i32,
}

/// `HeaderValueOption.HeaderAppendAction.OVERWRITE_IF_EXISTS_OR_ADD`.
pub const OVERWRITE_IF_EXISTS_OR_ADD: i32 = 2;

/// `envoy.config.core.v3.HeaderValue`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct HeaderValue {
    #[prost(string, tag = "1")]
    pub key: String,
    #[prost(string, tag = "2")]
    pub value: String,
}

/// `envoy.type.v3.HttpStatus`: the code is the HTTP status itself.
#[derive(Clone, PartialEq, prost::Message)]
pub struct HttpStatus {
    #[prost(int32, tag = "1")]
    pub code: i32,
}

/// `google.rpc.Status`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct RpcStatus {
    #[prost(int32, tag = "1")]
    pub code: i32,
    #[prost(string, tag = "2")]
    pub message: String,
}

/// `google.rpc.Code.OK` and `PERMISSION_DENIED`: any code but OK is a
/// refusal, whose status, headers and body are the denied response's.
pub const RPC_OK: i32 = 0;
pub const RPC_PERMISSION_DENIED: i32 = 7;

/// `envoy.service.accesslog.v3.StreamAccessLogsMessage`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct StreamAccessLogsMessage {
    /// Sent on the first message of a stream alone.
    #[prost(message, optional, tag = "1")]
    pub identifier: Option<Identifier>,
    /// The other member of the oneof, `tcp_logs` (3), is not declared: the
    /// door sends HTTP logs alone.
    #[prost(message, optional, tag = "2")]
    pub http_logs: Option<HttpAccessLogEntries>,
}

/// `StreamAccessLogsMessage.Identifier`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Identifier {
    #[prost(string, tag = "2")]
    pub log_name: String,
}

/// `StreamAccessLogsMessage.HTTPAccessLogEntries`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct HttpAccessLogEntries {
    #[prost(message, repeated, tag = "1")]
    pub log_entry: Vec<HttpAccessLogEntry>,
}

/// `envoy.data.accesslog.v3.HTTPAccessLogEntry`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct HttpAccessLogEntry {
    #[prost(message, optional, tag = "1")]
    pub common_properties: Option<AccessLogCommon>,
    #[prost(message, optional, tag = "3")]
    pub request: Option<HttpRequestProperties>,
    #[prost(message, optional, tag = "4")]
    pub response: Option<HttpResponseProperties>,
}

/// `envoy.data.accesslog.v3.AccessLogCommon`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct AccessLogCommon {
    /// When the door got the request's first byte, by the door's clock.
    #[prost(message, optional, tag = "5")]
    pub start_time: Option<prost_types::Timestamp>,
    /// From `start_time` to the answer's last byte sent to the caller.
    #[prost(message, optional, tag = "12")]
    pub time_to_last_downstream_tx_byte: Option<prost_types::Duration>,
    /// From `start_time` to the end of the stream: the request's whole
    /// time, when the line has no last byte sent (a reset stream).
    #[prost(message, optional, tag = "23")]
    pub duration: Option<prost_types::Duration>,
    /// The route's name: `<team>/<agent>`, or the candidate route's.
    #[prost(string, tag = "19")]
    pub route_name: String,
    /// From `start_time` to the first byte of the router's answer: none
    /// when the door got no answer from the router.
    #[prost(message, optional, tag = "9")]
    pub time_to_first_upstream_rx_byte: Option<prost_types::Duration>,
    /// What went wrong with the request, in Envoy's words.
    #[prost(message, optional, tag = "16")]
    pub response_flags: Option<ResponseFlags>,
    /// The request's dynamic metadata. The driver reads the door's own
    /// namespace, `tenir.door.answer`, alone: whether the answer carried
    /// the router's `x-envoy-upstream-service-time`.
    #[prost(message, optional, tag = "17")]
    pub metadata: Option<Metadata>,
    /// Why the connection to the router failed, when it did.
    #[prost(string, tag = "18")]
    pub upstream_transport_failure_reason: String,
}

/// `envoy.data.accesslog.v3.ResponseFlags`: the flags this server names in
/// its log, each by Envoy's short code.
#[derive(Clone, PartialEq, prost::Message)]
pub struct ResponseFlags {
    #[prost(bool, tag = "2")]
    pub no_healthy_upstream: bool,
    #[prost(bool, tag = "3")]
    pub upstream_request_timeout: bool,
    #[prost(bool, tag = "4")]
    pub local_reset: bool,
    #[prost(bool, tag = "5")]
    pub upstream_remote_reset: bool,
    #[prost(bool, tag = "6")]
    pub upstream_connection_failure: bool,
    #[prost(bool, tag = "7")]
    pub upstream_connection_termination: bool,
    #[prost(bool, tag = "8")]
    pub upstream_overflow: bool,
    #[prost(bool, tag = "9")]
    pub no_route_found: bool,
    #[prost(bool, tag = "15")]
    pub downstream_connection_termination: bool,
    #[prost(bool, tag = "16")]
    pub upstream_retry_limit_exceeded: bool,
    #[prost(bool, tag = "17")]
    pub stream_idle_timeout: bool,
    #[prost(bool, tag = "19")]
    pub downstream_protocol_error: bool,
    #[prost(bool, tag = "20")]
    pub upstream_max_stream_duration_reached: bool,
    #[prost(bool, tag = "23")]
    pub duration_timeout: bool,
    #[prost(bool, tag = "24")]
    pub upstream_protocol_error: bool,
    #[prost(bool, tag = "26")]
    pub overload_manager: bool,
    #[prost(bool, tag = "28")]
    pub downstream_remote_reset: bool,
}

impl ResponseFlags {
    /// The flags set, by Envoy's short codes, as its text access log
    /// writes them: `UC,DC`, or `-` for none.
    pub fn codes(&self) -> String {
        let codes: Vec<&str> = [
            (self.no_healthy_upstream, "UH"),
            (self.upstream_request_timeout, "UT"),
            (self.local_reset, "LR"),
            (self.upstream_remote_reset, "UR"),
            (self.upstream_connection_failure, "UF"),
            (self.upstream_connection_termination, "UC"),
            (self.upstream_overflow, "UO"),
            (self.no_route_found, "NR"),
            (self.downstream_connection_termination, "DC"),
            (self.upstream_retry_limit_exceeded, "URX"),
            (self.stream_idle_timeout, "SI"),
            (self.downstream_protocol_error, "DPE"),
            (self.upstream_max_stream_duration_reached, "UMSDR"),
            (self.duration_timeout, "DT"),
            (self.upstream_protocol_error, "UPE"),
            (self.overload_manager, "OM"),
            (self.downstream_remote_reset, "DR"),
        ]
        .into_iter()
        .filter_map(|(set, code)| set.then_some(code))
        .collect();
        if codes.is_empty() {
            "-".to_owned()
        } else {
            codes.join(",")
        }
    }
}

/// `envoy.data.accesslog.v3.HTTPRequestProperties`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct HttpRequestProperties {
    #[prost(string, tag = "5")]
    pub path: String,
    /// The request's `x-request-id`, which the door makes.
    #[prost(string, tag = "9")]
    pub request_id: String,
    /// The headers the door's access log names:
    /// `tenir-session` and `ate-target-actor`.
    #[prost(map = "string, string", tag = "13")]
    pub request_headers: HashMap<String, String>,
}

/// `envoy.data.accesslog.v3.HTTPResponseProperties`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct HttpResponseProperties {
    /// A `google.protobuf.UInt32Value`.
    #[prost(message, optional, tag = "1")]
    pub response_code: Option<u32>,
    /// The bytes of the answer's body sent to the caller: the access log
    /// carries no body, and Agent Substrate's router's
    /// `503 … connection termination` ([`CONNECTION_TERMINATION`]) is 95.
    #[prost(uint64, tag = "3")]
    pub response_body_bytes: u64,
    /// Why the door answered with this status, in Envoy's words:
    /// `via_upstream` for an answer the router sent, else the door's own
    /// reply, such as
    /// `upstream_reset_before_response_started{connection_termination}`.
    #[prost(string, tag = "6")]
    pub response_code_details: String,
}

/// The body of the answer Agent Substrate's router, an Envoy, gives a
/// request whose actor's process is gone, or that a suspend cut (the
/// caller read it at the door on a real Agent Substrate). The door passes it on as it is.
pub const CONNECTION_TERMINATION: &str = "upstream connect error or disconnect/reset before headers. reset reason: connection termination";

/// `envoy.service.accesslog.v3.StreamAccessLogsResponse`: empty.
#[derive(Clone, PartialEq, prost::Message)]
pub struct StreamAccessLogsResponse {}

/// `grpc.health.v1.HealthCheckRequest`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct HealthCheckRequest {
    #[prost(string, tag = "1")]
    pub service: String,
}

/// `grpc.health.v1.HealthCheckResponse`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct HealthCheckResponse {
    /// `ServingStatus`: [`SERVING`] or [`NOT_SERVING`].
    #[prost(int32, tag = "1")]
    pub status: i32,
}

/// `HealthCheckResponse.ServingStatus`.
pub const SERVING: i32 = 1;
pub const NOT_SERVING: i32 = 2;

/// The stubs of `envoy.service.auth.v3.Authorization`.
#[allow(clippy::all, clippy::pedantic, missing_docs)]
pub mod authorization {
    include!(concat!(
        env!("OUT_DIR"),
        "/envoy.service.auth.v3.Authorization.rs"
    ));
}

/// The stubs of `envoy.service.accesslog.v3.AccessLogService`.
#[allow(clippy::all, clippy::pedantic, missing_docs)]
pub mod access_log {
    include!(concat!(
        env!("OUT_DIR"),
        "/envoy.service.accesslog.v3.AccessLogService.rs"
    ));
}

/// The stubs of `grpc.health.v1.Health`, `Check` alone.
#[allow(clippy::all, clippy::pedantic, missing_docs)]
pub mod health {
    include!(concat!(env!("OUT_DIR"), "/grpc.health.v1.Health.rs"));
}
