// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The GitOps engine: whether it applied a revision of the record, and
//! whether what it applied is healthy; and the one write, the commit of the
//! record that the keeper pins its applications to. The engine's ordering
//! marks belong to the renderer (`tenir_packs::render`), not to this adapter.

pub mod argo;

use std::future::Future;

use serde::Serialize;

use crate::Error;

/// Where one of the engine's applications takes the record from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Target {
    /// The revision it follows: a branch, or the commit it is pinned to.
    pub revision: String,
    /// The commit it last synced; `None` before it has synced one, as on a
    /// cluster whose platform is not built yet.
    pub synced: Option<String>,
    /// Whether it keeps a pin: the engine leaves its revision as the keeper
    /// set it, rather than putting back the one the record renders.
    pub keeps_a_pin: bool,
}

/// Whether `revision` names a commit in full, as a pin does, rather than a
/// branch.
pub fn is_commit(revision: &str) -> bool {
    matches!(revision.len(), 40 | 64) && revision.bytes().all(|b| b.is_ascii_hexdigit())
}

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
    /// The engine's operation at the revision ended in success.
    pub succeeded: bool,
    /// It did, and the application is healthy: every wave is done, the last
    /// one too.
    pub finished: bool,
    /// Each object asked about that the revision no longer holds and the
    /// cluster still has. `None` while the engine has not compared the
    /// revision, or could not.
    pub left: Option<Vec<ObjectRef>>,
}

pub trait GitOpsEngine: Sync {
    /// Where `app` takes the record from. An engine that cannot say cannot
    /// be pinned.
    fn target(&self, app: &AppRef) -> impl Future<Output = Result<Target, Error>> + Send {
        async move {
            Err(Error::Unpinned(format!(
                "the GitOps engine cannot say where {}/{} takes the record from",
                app.namespace, app.name
            )))
        }
    }

    /// Pins `app` to the commit `revision`: it applies that commit of the
    /// record and nothing else until it is pinned again.
    fn pin(&self, app: &AppRef, revision: &str) -> impl Future<Output = Result<(), Error>> + Send {
        let _ = revision;
        async move {
            Err(Error::Unpinned(format!(
                "the GitOps engine cannot pin {}/{}",
                app.namespace, app.name
            )))
        }
    }

    /// What the engine reports for `app` against the revision `revision`.
    /// An application that does not exist is an error.
    fn applied(
        &self,
        app: &AppRef,
        revision: &str,
    ) -> impl Future<Output = Result<Applied, Error>> + Send;

    /// Since when the engine has had `app`: it applied nothing of it before,
    /// as after Tenir was taken off the cluster and installed again. `None`
    /// when the engine does not say.
    fn since(
        &self,
        app: &AppRef,
    ) -> impl Future<Output = Result<Option<jiff::Timestamp>, Error>> + Send {
        let _ = app;
        async { Ok(None) }
    }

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
                    succeeded: true,
                    finished: true,
                    left: Some(Vec::new()),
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
