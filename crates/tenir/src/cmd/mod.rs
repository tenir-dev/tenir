// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

pub mod accept;
pub mod agent;
pub mod apply;
pub mod console;
pub mod copy_images;
pub mod decide;
pub mod declare;
pub mod engine_job;
pub mod ensure_secret;
pub mod follows;
pub mod forward;
pub mod init;
pub mod install;
pub mod keeper;
pub mod login;
pub mod on;
pub mod onboard;
pub mod person;
pub mod pin;
pub mod preflight;
pub mod render;
pub mod restart;
pub mod retire;
pub mod run;
pub mod run_driver;
pub mod slack;
pub mod starts;
pub mod status;
pub mod verify;
pub mod wrap;

use tenir_packs::Index;

/// The packs built into this binary.
pub fn packs() -> anyhow::Result<Index> {
    Index::builtin().map_err(|errors| {
        let lines: Vec<String> = errors.iter().map(ToString::to_string).collect();
        anyhow::anyhow!("the packs in this build are invalid: {}", lines.join("; "))
    })
}

/// A digest cut to its first twelve hex digits; any other version as it is.
pub fn short_version(version: &str) -> String {
    match version.strip_prefix("sha256:") {
        Some(hex) if hex.len() > 12 => format!("sha256:{}…", &hex[..12]),
        _ => version.to_owned(),
    }
}
