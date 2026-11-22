// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Argo CD: an Application's sync and health, from its status.

use kube::api::ApiResource;
use kube::core::GroupVersionKind;
use serde_json::Value;

use super::{AppRef, Applied, GitOpsEngine};
use crate::{Error, Reader};

pub struct ArgoCd<'r> {
    reader: &'r Reader,
}

impl<'r> ArgoCd<'r> {
    pub fn new(reader: &'r Reader) -> Self {
        Self { reader }
    }
}

fn applications() -> ApiResource {
    ApiResource::from_gvk_with_plural(
        &GroupVersionKind::gvk("argoproj.io", "v1alpha1", "Application"),
        "applications",
    )
}

impl GitOpsEngine for ArgoCd<'_> {
    async fn applied(&self, app: &AppRef, revision: &str) -> Result<Applied, Error> {
        let object = self
            .reader
            .get_dynamic(&applications(), Some(&app.namespace), &app.name)
            .await?
            .ok_or_else(|| Error::Missing(format!("application {}/{}", app.namespace, app.name)))?;
        Ok(from_status(&object.data, revision))
    }
}

/// Reads an Application's status. Synced means the sync status is `Synced`
/// at the revision asked about; healthy means the health status is
/// `Healthy`. The message is the last failed operation's, else the health's,
/// else the first condition's.
pub fn from_status(application: &Value, revision: &str) -> Applied {
    let status = &application["status"];
    let synced_revision = status["sync"]["revision"].as_str().map(str::to_owned);
    let synced = status["sync"]["status"].as_str() == Some("Synced")
        && synced_revision.as_deref() == Some(revision);
    let healthy = status["health"]["status"].as_str() == Some("Healthy");
    let operation = &status["operationState"];
    let failed_operation = matches!(operation["phase"].as_str(), Some("Failed" | "Error"))
        .then(|| operation["message"].as_str())
        .flatten();
    let message = failed_operation
        .or_else(|| status["health"]["message"].as_str())
        .or_else(|| status["conditions"][0]["message"].as_str())
        .map(str::to_owned);
    Applied {
        revision: synced_revision,
        synced,
        healthy,
        message: if synced && healthy { None } else { message },
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const REVISION: &str = "3f9c2e1d4b5a69788796a5b4c3d2e1f0a9b8c7d6";

    #[test]
    fn synced_and_healthy_at_the_revision() {
        let app = json!({ "status": {
            "sync": { "status": "Synced", "revision": REVISION },
            "health": { "status": "Healthy" },
        }});
        let applied = from_status(&app, REVISION);
        assert!(applied.synced && applied.healthy && applied.message.is_none());
    }

    #[test]
    fn synced_at_another_revision_is_not_synced() {
        let app = json!({ "status": {
            "sync": { "status": "Synced", "revision": "0000000000000000000000000000000000000000" },
            "health": { "status": "Healthy" },
        }});
        let applied = from_status(&app, REVISION);
        assert!(!applied.synced);
        assert_eq!(
            applied.revision.as_deref(),
            Some("0000000000000000000000000000000000000000")
        );
    }

    #[test]
    fn a_refused_object_is_the_message() {
        let app = json!({ "status": {
            "sync": { "status": "OutOfSync", "revision": REVISION },
            "health": { "status": "Healthy" },
            "operationState": {
                "phase": "Failed",
                "message": "one or more objects failed to apply, reason: resource :Namespace is not permitted in project tenir-apps",
            },
        }});
        let applied = from_status(&app, REVISION);
        assert!(!applied.synced);
        assert_eq!(
            applied.message.as_deref(),
            Some(
                "one or more objects failed to apply, reason: resource :Namespace is not permitted in project tenir-apps"
            )
        );
    }

    #[test]
    fn degraded_says_why() {
        let app = json!({ "status": {
            "sync": { "status": "Synced", "revision": REVISION },
            "health": { "status": "Degraded", "message": "Job has reached the specified backoff limit" },
        }});
        let applied = from_status(&app, REVISION);
        assert!(applied.synced && !applied.healthy);
        assert_eq!(
            applied.message.as_deref(),
            Some("Job has reached the specified backoff limit")
        );
    }
}
