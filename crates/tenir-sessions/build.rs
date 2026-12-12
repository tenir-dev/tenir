// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Generates the server and client stubs of the three gRPC services on the
//! driver's port (design 19.6), with `tonic_build::manual`, for messages
//! written by hand in `src/door/envoy.rs` with Envoy's and gRPC's field
//! numbers: no `.proto` file is vendored and no protoc is needed.
//!
//! - `envoy.service.auth.v3.Authorization/Check`: Envoy's external
//!   authorisation.
//! - `envoy.service.accesslog.v3.AccessLogService/StreamAccessLogs`: Envoy's
//!   gRPC access log, a stream from the door.
//! - `grpc.health.v1.Health/Check`: gRPC's health check. `Watch` is not
//!   generated, so a call of it is answered `UNIMPLEMENTED`.
//!
//! The clients are for the crate's tests, which play the door.

use tonic_prost_build::manual::{Builder, Method, Service};

const CODEC: &str = "tonic_prost::ProstCodec";

fn method(
    name: &str,
    route: &str,
    input: &str,
    output: &str,
) -> tonic_prost_build::manual::MethodBuilder {
    Method::builder()
        .name(name)
        .route_name(route)
        .input_type(format!("crate::door::envoy::{input}"))
        .output_type(format!("crate::door::envoy::{output}"))
        .codec_path(CODEC)
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let authorization = Service::builder()
        .name("Authorization")
        .package("envoy.service.auth.v3")
        .method(method("check", "Check", "CheckRequest", "CheckResponse").build())
        .build();
    let access_log = Service::builder()
        .name("AccessLogService")
        .package("envoy.service.accesslog.v3")
        .method(
            method(
                "stream_access_logs",
                "StreamAccessLogs",
                "StreamAccessLogsMessage",
                "StreamAccessLogsResponse",
            )
            .client_streaming()
            .build(),
        )
        .build();
    let health = Service::builder()
        .name("Health")
        .package("grpc.health.v1")
        .method(
            method(
                "check",
                "Check",
                "HealthCheckRequest",
                "HealthCheckResponse",
            )
            .build(),
        )
        .build();
    Builder::new().compile(&[authorization, access_log, health]);
}
