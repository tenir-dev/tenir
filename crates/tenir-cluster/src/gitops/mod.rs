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

/// One object of an application: its API group (empty for the core one),
/// kind, namespace (empty for a cluster-wide object, or for one that takes
/// the application's) and name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct ObjectRef {
    pub group: String,
    pub kind: String,
    pub namespace: String,
    pub name: String,
}

impl ObjectRef {
    /// Whether `other`, as the engine names it, is this object. An object
    /// rendered without a namespace takes the application's, which the
    /// engine names.
    pub fn is(&self, other: &ObjectRef) -> bool {
        self.group == other.group
            && self.kind == other.kind
            && self.name == other.name
            && (self.namespace.is_empty() || self.namespace == other.namespace)
    }
}

impl std::fmt::Display for ObjectRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = if self.group.is_empty() {
            self.kind.clone()
        } else {
            format!("{}/{}", self.group, self.kind)
        };
        if self.namespace.is_empty() {
            write!(f, "{kind} {}", self.name)
        } else {
            write!(f, "{kind} {}/{}", self.namespace, self.name)
        }
    }
}

/// What the engine reports for some objects of an application at a
/// revision.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ObjectsApplied {
    /// Each object asked about that the engine does not list as synced at
    /// the revision, with why.
    pub unsynced: Vec<(ObjectRef, String)>,
    /// Each object asked about that the engine names as failed: a task that
    /// failed, or what its health says it is degraded by.
    pub failed: Vec<(ObjectRef, String)>,
    /// The engine's operation at the revision ended in failure, in its words.
    pub operation_failed: Option<String>,
    /// Each object the engine's operation at the revision has applied so
    /// far, of all the application's: the engine applies a wave once every
    /// earlier wave's objects are healthy, so one of a later wave says that
    /// an earlier wave is done.
    pub applied_now: Vec<ObjectRef>,
    /// The engine's operation at the revision ended in success and the
    /// application is healthy: every wave is done, the last one too.
    pub finished: bool,
}

pub trait GitOpsEngine: Sync {
    /// What the engine reports for `app` against the revision `revision`.
    /// An application that does not exist is an error.
    fn applied(
        &self,
        app: &AppRef,
        revision: &str,
    ) -> impl Future<Output = Result<Applied, Error>> + Send;

    /// What the engine reports for `objects` of `app` against `revision`.
    /// Without a reading of each object, the whole application stands for
    /// each: all applied, and every wave done, once it is synced and
    /// healthy; none before.
    fn objects_applied(
        &self,
        app: &AppRef,
        revision: &str,
        objects: &[ObjectRef],
    ) -> impl Future<Output = Result<ObjectsApplied, Error>> + Send {
        async move {
            let applied = self.applied(app, revision).await?;
            if applied.synced && applied.healthy {
                return Ok(ObjectsApplied {
                    finished: true,
                    ..ObjectsApplied::default()
                });
            }
            let why = applied.message.unwrap_or_else(|| "not applied yet".into());
            Ok(ObjectsApplied {
                unsynced: objects.iter().map(|o| (o.clone(), why.clone())).collect(),
                ..ObjectsApplied::default()
            })
        }
    }
}
