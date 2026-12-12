// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Generates, with protox so that no protoc is needed:
//!
//! - the guest services' client, from the Agent Substrate pack's vendored
//!   proto;
//! - the control API's client, from the proto that the AX pack vendors, as
//!   `crates/tenir-ax/build.rs` reads it: there is one copy of
//!   `ateapi.proto`, and this crate does not vendor another. The server side
//!   is generated too, for the fake server that the tests of this crate and
//!   of the crates that call the API use.

use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?);

    let guest = manifest.join("../../packs/agent-substrate/proto");
    println!("cargo:rerun-if-changed={}", guest.display());
    let descriptors = protox::compile(["ateenv/v1alpha/guest.proto"], [&guest])?;
    tonic_prost_build::configure()
        .build_server(false)
        .compile_fds(descriptors)?;

    let control = manifest.join("../../packs/ax/proto");
    println!("cargo:rerun-if-changed={}", control.display());
    let descriptors = protox::compile(["api/ateapi/v1/ateapi.proto"], [&control])?;
    tonic_prost_build::configure()
        .build_server(true)
        .compile_fds(descriptors)?;
    Ok(())
}
