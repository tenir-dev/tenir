// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Generates the guest services' client from the Agent Substrate pack's
//! vendored proto, with protox, so that no protoc is needed.

use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?)
        .join("../../packs/agent-substrate/proto");
    println!("cargo:rerun-if-changed={}", root.display());
    let descriptors = protox::compile(["ateenv/v1alpha/guest.proto"], [&root])?;
    tonic_prost_build::configure()
        .build_server(false)
        .compile_fds(descriptors)?;
    Ok(())
}
