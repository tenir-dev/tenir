// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The registry's read credentials, where the charter or the install says
//! the keeper reads the registry with them. The kubelet fills a Secret's folder in a pod that
//! started before the Secret only later, so a missing file is not "no
//! sign-in": the keeper waits for it, for a time from its start, and then
//! goes on with a registry it cannot read. It never reads one as anyone.

use std::path::PathBuf;
use std::time::Instant;

/// The file of the registry's read credentials, which must be there.
#[derive(Debug, Clone)]
pub struct SignIn {
    pub file: PathBuf,
    /// The Secret that holds it.
    pub secret: String,
    /// Until when the keeper does nothing but wait for it.
    pub until: Instant,
}

impl SignIn {
    /// What is missing, while the file is. A file that cannot be looked for
    /// is not a file that is missing: each read says why it fails.
    pub fn missing(&self) -> Option<String> {
        matches!(self.file.try_exists(), Ok(false)).then(|| {
            format!(
                "the registry's read credentials are not there yet: {} does not exist, which the Secret {} holds",
                self.file.display(),
                self.secret
            )
        })
    }

    /// Whether the keeper still waits for a missing file.
    pub fn waits(&self) -> bool {
        Instant::now() < self.until
    }
}
