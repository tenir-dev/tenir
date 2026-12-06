//! Generates the client of Agent Substrate v1.0.1's control API from the proto
//! that Tenir's AX pack vendors, with protox, as tenir-ax does.
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?).join("../../../packs/ax/proto");
    println!("cargo:rerun-if-changed={}", root.display());
    let descriptors = protox::compile(["api/ateapi/v1/ateapi.proto"], [&root])?;
    tonic_prost_build::configure()
        .build_server(false)
        .compile_fds(descriptors)?;
    Ok(())
}
