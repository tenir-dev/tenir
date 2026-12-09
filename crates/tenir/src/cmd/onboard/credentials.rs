// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What is left of the registry's credentials in onboarding: Tenir reads no
//! credential file and writes no Secret for the registry. The person makes
//! the Secrets the charter's `registry` names, and sets the record's secret
//! that the gate's workflow signs in with when a registry asks for it. A
//! state of 0.8.0 or 0.8.1 kept the paths of the files it read then; they
//! fill in the commands that make the Secrets, and nothing reads them.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// The record's secret that the gate's workflow signs in with.
pub const RECORD_SECRET: &str = "TENIR_REGISTRY_AUTH";

/// The files that a state of 0.8.0 or 0.8.1 kept, by their paths.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Files {
    /// `--registry-auth` of 0.8.x: the credentials that pushed to the registry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push: Option<PathBuf>,
    /// `--registry-read-auth` of 0.8.x: read-only credentials for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read: Option<PathBuf>,
    /// `--pull-secret` of 0.8.x, which wrote a pull secret.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pull_secret: bool,
}

impl Files {
    pub fn is_empty(&self) -> bool {
        self.push.is_none() && self.read.is_none() && !self.pull_secret
    }
}

/// The registry's host, as its path begins.
pub fn host(registry: &str) -> &str {
    registry.split('/').next().unwrap_or(registry)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    /// A state of 0.8.x keeps loading, with the paths of its files.
    #[test]
    fn the_files_of_a_state_of_0_8_still_load() {
        let files: Files = serde_json::from_str(
            r#"{"push": "/home/me/push.json", "read": "/home/me/read.json", "pullSecret": true}"#,
        )
        .unwrap();
        assert_eq!(files.read.as_deref(), Some(Path::new("/home/me/read.json")));
        assert!(!files.is_empty());
        assert_eq!(host("registry.example.com/acme"), "registry.example.com");
    }
}
