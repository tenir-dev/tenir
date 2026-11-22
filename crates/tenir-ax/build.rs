// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Generates AX's gRPC client from the AX pack's vendored protos, with protox,
//! so that no protoc is needed.

use std::path::PathBuf;

const PROTOS: &[&str] = &[
    "pkg/apis/v1alpha1/ax.proto",
    "pkg/apis/v1alpha1/common.proto",
    "pkg/apis/v1alpha1/gateway.proto",
    "pkg/apis/v1alpha1/model.proto",
    "pkg/apis/v1alpha1/task.proto",
    "pkg/apis/v1alpha1/workspace.proto",
];

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?).join("../../packs/ax/proto");
    println!("cargo:rerun-if-changed={}", root.display());
    let descriptors = protox::compile(PROTOS, [&root])?;
    tonic_prost_build::configure()
        .build_server(false)
        .compile_fds(descriptors)?;
    Ok(())
}
