// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The GitOps engine, read only: whether it applied a revision of the record,
//! and whether what it applied is healthy. The engine's ordering marks belong
//! to the renderer (`tenir_packs::render`), not to this adapter.

pub mod argo;

use std::future::Future;

use serde::Serialize;

use crate::Error;

/// One of the engine's applications.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppRef {
    pub namespace: String,
    pub name: String,
}

/// What the engine reports for an application at a revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Applied {
    /// The revision the engine last synced.
    pub revision: Option<String>,
    /// Whether that is the revision asked about, and nothing is out of sync.
    pub synced: bool,
    pub healthy: bool,
    /// Why not, in the engine's words.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

pub trait GitOpsEngine {
    /// What the engine reports for `app` against the revision `revision`.
    /// An application that does not exist is an error.
    fn applied(
        &self,
        app: &AppRef,
        revision: &str,
    ) -> impl Future<Output = Result<Applied, Error>> + Send;
}
