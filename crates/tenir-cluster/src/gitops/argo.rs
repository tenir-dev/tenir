// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Argo CD: an Application's sync and health, from its status, and the
//! commit the keeper pins it to.

use kube::api::{ApiResource, DynamicObject, Patch, PatchParams};
use kube::core::GroupVersionKind;
use kube::{Api, Client};
use serde_json::{Value, json};

use super::{AppRef, Applied, GitOpsEngine, ObjectRef, ObjectsApplied, Target, is_commit};
use crate::{Error, Reader, Writer};

/// The field the keeper pins, which the application `tenir-system` leaves
/// as the keeper set it, by its `ignoreDifferences`.
pub const PINNED_FIELD: &str = "/spec/source/targetRevision";

pub struct ArgoCd<'r> {
    reader: &'r Reader,
    writer: Option<Client>,
}

impl<'r> ArgoCd<'r> {
    pub fn new(reader: &'r Reader) -> Self {
        Self {
            reader,
            writer: None,
        }
    }

    /// Pins the applications through `writer`'s account, whose rights are
    /// to patch Tenir's applications and nothing else in Argo CD.
    pub fn pinning_with(mut self, writer: &Writer) -> Self {
        self.writer = Some(writer.client.clone());
        self
    }

    async fn application(&self, app: &AppRef) -> Result<Value, Error> {
        Ok(self.found(app).await?.data)
    }

    async fn found(&self, app: &AppRef) -> Result<DynamicObject, Error> {
        self.reader
            .get_dynamic(&applications(), Some(&app.namespace), &app.name)
            .await?
            .ok_or_else(|| Error::Missing(format!("application {}/{}", app.namespace, app.name)))
    }
}

/// Where an Application takes the record from, from its spec and status.
/// It keeps a pin when an application leaves its revision alone: Argo CD
/// ignores the field on Applications and respects that when it syncs.
pub fn target_of(application: &Value, apps: &[Value]) -> Target {
    let ignores = |app: &Value| {
        let ignored = app["spec"]["ignoreDifferences"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|rule| {
                rule["kind"].as_str() == Some("Application")
                    && rule["jsonPointers"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|p| p.as_str() == Some(PINNED_FIELD))
            });
        let respected = app["spec"]["syncPolicy"]["syncOptions"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|o| o.as_str() == Some("RespectIgnoreDifferences=true"));
        ignored && respected
    };
    Target {
        revision: application["spec"]["source"]["targetRevision"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        // While Argo CD cannot read the application's path, as before the
        // first build puts it on main, its status repeats the revision it
        // follows, a branch, in place of the commit. The last one it
        // applied, if any, is then in its history.
        synced: std::iter::once(&application["status"]["sync"]["revision"])
            .chain(
                application["status"]["history"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .rev()
                    .map(|applied| &applied["revision"]),
            )
            .filter_map(Value::as_str)
            .find(|r| is_commit(r))
            .map(str::to_owned),
        keeps_a_pin: apps.iter().any(ignores),
    }
}

fn applications() -> ApiResource {
    ApiResource::from_gvk_with_plural(
        &GroupVersionKind::gvk("argoproj.io", "v1alpha1", "Application"),
        "applications",
    )
}

impl GitOpsEngine for ArgoCd<'_> {
    /// The application's revision, what it last synced, and whether an
    /// application of its namespace, the one that applies Tenir's
    /// applications, leaves the revision as the keeper pins it.
    async fn target(&self, app: &AppRef) -> Result<Target, Error> {
        let application = self.application(app).await?;
        let all = self
            .reader
            .list_dynamic(
                &applications(),
                Some(&app.namespace),
                &kube::api::ListParams::default(),
            )
            .await?;
        let apps: Vec<Value> = all.items.into_iter().map(|o| o.data).collect();
        Ok(target_of(&application, &apps))
    }

    async fn pin(&self, app: &AppRef, revision: &str) -> Result<(), Error> {
        let Some(client) = &self.writer else {
            return Err(Error::Unpinned(
                "the keeper has no account to pin Argo CD's applications with".into(),
            ));
        };
        let api: Api<DynamicObject> =
            Api::namespaced_with(client.clone(), &app.namespace, &applications());
        let patch = json!({ "spec": { "source": { "targetRevision": revision } } });
        api.patch(&app.name, &PatchParams::default(), &Patch::Merge(&patch))
            .await?;
        Ok(())
    }

    /// When the Application was made.
    async fn since(&self, app: &AppRef) -> Result<Option<jiff::Timestamp>, Error> {
        let made = self.found(app).await?.metadata.creation_timestamp;
        Ok(made.and_then(|t| jiff::Timestamp::from_second(t.0.as_second()).ok()))
    }

    async fn applied(&self, app: &AppRef, revision: &str) -> Result<Applied, Error> {
        let object = self
            .reader
            .get_dynamic(&applications(), Some(&app.namespace), &app.name)
            .await?
            .ok_or_else(|| Error::Missing(format!("application {}/{}", app.namespace, app.name)))?;
        Ok(from_status(&object.data, revision))
    }

    async fn objects_applied(
        &self,
        app: &AppRef,
        revision: &str,
        objects: &[ObjectRef],
    ) -> Result<ObjectsApplied, Error> {
        let object = self
            .reader
            .get_dynamic(&applications(), Some(&app.namespace), &app.name)
            .await?
            .ok_or_else(|| Error::Missing(format!("application {}/{}", app.namespace, app.name)))?;
        Ok(objects_from_status(&object.data, revision, objects))
    }
}

/// An object as an Application's status names it.
fn named(value: &Value) -> ObjectRef {
    let text = |key: &str| value[key].as_str().unwrap_or_default().to_owned();
    ObjectRef {
        group: text("group"),
        kind: text("kind"),
        namespace: text("namespace"),
        name: text("name"),
    }
}

/// The object a degraded health's message names, as Argo CD writes it:
/// `Caused by <group>/<Kind>:<namespace>/<name>`, the group empty for the
/// core one and the namespace for a cluster-wide object.
fn cause(message: &str) -> Option<ObjectRef> {
    let named = message.strip_prefix("Caused by ")?;
    let (kind, object) = named.split_once(':')?;
    let (group, kind) = kind.rsplit_once('/').unwrap_or(("", kind));
    let (namespace, name) = object.rsplit_once('/').unwrap_or(("", object));
    Some(ObjectRef {
        group: group.to_owned(),
        kind: kind.to_owned(),
        namespace: namespace.to_owned(),
        name: name.to_owned(),
    })
}

/// Reads `objects` in an Application's status. Argo CD keeps each object's
/// health in its application tree, not in the Application: so an object is
/// applied once the status, compared at `revision`, lists it as synced, and
/// its wave is done once the operation at `revision` has applied an object
/// of a later wave, or has ended in success with the application healthy.
/// A failed object is one the last operation's result names as failed, or
/// the one the application's degraded health names as its cause.
pub fn objects_from_status(
    application: &Value,
    revision: &str,
    objects: &[ObjectRef],
) -> ObjectsApplied {
    let status = &application["status"];
    let compared = status["sync"]["revision"].as_str() == Some(revision);
    let listed: Vec<(ObjectRef, &str)> = status["resources"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| (named(r), r["status"].as_str().unwrap_or_default()))
        .collect();
    let unsynced = objects
        .iter()
        .filter_map(|wanted| {
            let why = if !compared {
                format!("Argo CD has not compared {revision} yet")
            } else {
                match listed.iter().find(|(o, _)| wanted.is(o)) {
                    Some((_, "Synced")) => return None,
                    Some((_, state)) => format!("{state} at {revision}"),
                    None => format!("not among the application's objects at {revision}"),
                }
            };
            Some((wanted.clone(), why))
        })
        .collect();
    let operation = &status["operationState"];
    let at_revision = [
        &operation["syncResult"]["revision"],
        &operation["operation"]["sync"]["revision"],
    ]
    .iter()
    .any(|r| r.as_str() == Some(revision));
    let operation_failed = (at_revision
        && matches!(operation["phase"].as_str(), Some("Failed" | "Error")))
    .then(|| {
        operation["message"]
            .as_str()
            .unwrap_or("the sync failed")
            .to_owned()
    });
    let mut named_failed: Vec<(ObjectRef, String)> = Vec::new();
    let mut applied_now = Vec::new();
    if at_revision {
        for result in operation["syncResult"]["resources"]
            .as_array()
            .into_iter()
            .flatten()
        {
            applied_now.push(named(result));
            let failed = matches!(result["hookPhase"].as_str(), Some("Failed" | "Error"))
                || result["status"].as_str() == Some("SyncFailed");
            if failed {
                let why = result["message"].as_str().unwrap_or("failed").to_owned();
                named_failed.push((named(result), why));
            }
        }
    }
    if compared
        && status["health"]["status"].as_str() == Some("Degraded")
        && let Some(message) = status["health"]["message"].as_str()
        && let Some(object) = cause(message)
    {
        named_failed.push((object, format!("Argo CD rates it Degraded: {message}")));
    }
    let failed = objects
        .iter()
        .filter_map(|wanted| {
            named_failed
                .iter()
                .find(|(o, _)| wanted.is(o))
                .map(|(_, why)| (wanted.clone(), why.clone()))
        })
        .collect();
    let finished = at_revision
        && operation["phase"].as_str() == Some("Succeeded")
        && status["health"]["status"].as_str() == Some("Healthy");
    ObjectsApplied {
        unsynced,
        failed,
        operation_failed,
        applied_now,
        finished,
    }
}

/// The objects that Argo CD applied, that the revision it compared no longer
/// holds, and that the cluster still has: what is left of a removal.
fn still_there(status: &Value) -> Option<String> {
    const NAMED: usize = 5;
    let left: Vec<String> = status["resources"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["requiresPruning"] == true)
        .map(|r| {
            let object = named(r);
            if object.namespace.is_empty() {
                format!("{} {}", object.kind, object.name)
            } else {
                format!("{} {}/{}", object.kind, object.namespace, object.name)
            }
        })
        .collect();
    let more = match left.len().saturating_sub(NAMED) {
        0 => String::new(),
        n => format!(" and {n} more"),
    };
    let named = left.iter().take(NAMED).cloned().collect::<Vec<_>>();
    (!left.is_empty()).then(|| format!("still on the cluster: {}{more}", named.join(", ")))
}

/// Reads an Application's status. Synced means the sync status is `Synced`
/// at the revision asked about; healthy means the health status is
/// `Healthy`. The message is the last failed operation's, else the health's,
/// else the first condition's, and after it what the revision no longer holds
/// and the cluster still does.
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
    let left = (synced_revision.as_deref() == Some(revision))
        .then(|| still_there(status))
        .flatten();
    let message = match (message, left) {
        (Some(message), Some(left)) => Some(format!("{message}; {left}")),
        (message, left) => message.or(left),
    };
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

    /// While Argo CD deletes what a revision no longer holds, the message says
    /// what is left, after what else Argo CD says.
    #[test]
    fn what_is_still_to_be_deleted_is_in_the_message() {
        let of = |left: usize, operation: Value| {
            let mut resources = vec![json!({ "kind": "Service", "name": "kept",
                "namespace": "kserve", "status": "OutOfSync" })];
            resources.push(json!({ "kind": "Namespace", "name": "kserve",
                "status": "OutOfSync", "requiresPruning": true }));
            resources.extend((1..left).map(|n| {
                json!({ "group": "apps", "kind": "Deployment", "name": format!("d{n}"),
                    "namespace": "kserve", "status": "OutOfSync", "requiresPruning": true })
            }));
            json!({ "status": {
                "sync": { "status": "OutOfSync", "revision": REVISION },
                "health": { "status": "Healthy" },
                "resources": resources,
                "operationState": operation,
            }})
        };
        let said = |app: &Value, at: &str| from_status(app, at).message;
        assert_eq!(
            said(&of(2, Value::Null), REVISION).as_deref(),
            Some("still on the cluster: Namespace kserve, Deployment kserve/d1")
        );
        let failed = json!({ "phase": "Failed", "message": "it timed out" });
        assert_eq!(
            said(&of(7, failed), REVISION).as_deref(),
            Some(
                "it timed out; still on the cluster: Namespace kserve, Deployment kserve/d1, \
                 Deployment kserve/d2, Deployment kserve/d3, Deployment kserve/d4 and 2 more"
            )
        );
        // What another revision no longer holds says nothing about this one.
        assert_eq!(said(&of(2, Value::Null), "main"), None);
    }

    fn object(group: &str, kind: &str, namespace: &str, name: &str) -> ObjectRef {
        ObjectRef {
            group: group.into(),
            kind: kind.into(),
            namespace: namespace.into(),
            name: name.into(),
        }
    }

    /// As Argo CD v3.6.1 left a first build whose access-policy Job failed
    /// at its wave: the earlier waves synced, the later ones never applied.
    fn failed_build() -> Value {
        json!({ "status": {
            "sync": { "status": "OutOfSync", "revision": REVISION },
            "health": { "status": "Degraded", "message": "Caused by batch/Job:tenir-install/agent-substrate-access-policy" },
            "resourceHealthSource": "appTree",
            "resources": [
                { "kind": "Namespace", "name": "tenir-install", "status": "Synced", "version": "v1" },
                { "group": "batch", "kind": "Job", "name": "agent-substrate-install", "namespace": "tenir-install", "status": "Synced", "syncWave": 1, "version": "v1" },
                { "group": "batch", "kind": "Job", "name": "agent-substrate-access-policy", "namespace": "tenir-install", "status": "Synced", "syncWave": 2, "version": "v1" },
                { "group": "apps", "kind": "Deployment", "name": "tenir-keeper", "namespace": "tenir-system", "status": "OutOfSync", "syncWave": 100, "version": "v1" },
            ],
            "operationState": {
                "phase": "Failed",
                "message": "one or more synchronization tasks completed unsuccessfully",
                "operation": { "sync": { "revision": REVISION } },
                "syncResult": { "revision": REVISION, "resources": [
                    { "group": "batch", "kind": "Job", "name": "agent-substrate-install", "namespace": "tenir-install", "hookPhase": "Succeeded", "status": "Synced", "message": "Reached expected number of succeeded pods" },
                    { "group": "batch", "kind": "Job", "name": "agent-substrate-access-policy", "namespace": "tenir-install", "hookPhase": "Failed", "status": "Synced", "message": "Job has reached the specified backoff limit" },
                ]},
            },
        }})
    }

    #[test]
    fn each_object_is_read_from_the_status_and_a_failed_one_is_named() {
        let install = object("batch", "Job", "tenir-install", "agent-substrate-install");
        let policy = object(
            "batch",
            "Job",
            "tenir-install",
            "agent-substrate-access-policy",
        );
        let keeper = object("apps", "Deployment", "", "tenir-keeper");
        let namespace = object("", "Namespace", "", "tenir-install");
        let read = objects_from_status(
            &failed_build(),
            REVISION,
            &[namespace, install, policy.clone(), keeper.clone()],
        );
        assert_eq!(
            read.unsynced,
            [(keeper, format!("OutOfSync at {REVISION}"))]
        );
        assert_eq!(
            read.failed,
            [(
                policy,
                "Job has reached the specified backoff limit".to_owned()
            )]
        );
        assert_eq!(
            read.operation_failed.as_deref(),
            Some("one or more synchronization tasks completed unsuccessfully")
        );
        assert_eq!(read.applied_now, [install_ref(), policy_ref()]);
        assert!(!read.finished);
    }

    fn install_ref() -> ObjectRef {
        object("batch", "Job", "tenir-install", "agent-substrate-install")
    }

    fn policy_ref() -> ObjectRef {
        object(
            "batch",
            "Job",
            "tenir-install",
            "agent-substrate-access-policy",
        )
    }

    #[test]
    fn a_sync_that_ended_healthy_is_finished_and_one_that_runs_is_not() {
        let mut app = failed_build();
        app["status"]["operationState"]["phase"] = json!("Succeeded");
        app["status"]["health"] = json!({ "status": "Healthy" });
        assert!(objects_from_status(&app, REVISION, &[]).finished);
        app["status"]["operationState"]["phase"] = json!("Running");
        let running = objects_from_status(&app, REVISION, &[]);
        assert!(!running.finished && running.operation_failed.is_none());
        assert!(
            !objects_from_status(&app, "0000000000000000000000000000000000000000", &[]).finished
        );
    }

    #[test]
    fn at_another_revision_nothing_is_applied_and_nothing_failed() {
        let read = objects_from_status(
            &failed_build(),
            "0000000000000000000000000000000000000000",
            &[object("", "Namespace", "", "tenir-install")],
        );
        assert_eq!(read.unsynced.len(), 1, "{read:?}");
        assert!(read.failed.is_empty() && read.operation_failed.is_none());
    }

    #[test]
    fn a_degraded_health_names_its_cause() {
        assert_eq!(
            cause("Caused by batch/Job:tenir-install/agent-substrate-access-policy"),
            Some(object(
                "batch",
                "Job",
                "tenir-install",
                "agent-substrate-access-policy"
            ))
        );
        assert_eq!(
            cause("Caused by /Namespace:/ax-system").map(|o| o.name),
            Some("ax-system".into())
        );
        assert_eq!(cause("Job has reached the specified backoff limit"), None);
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

    #[test]
    fn a_pin_is_kept_only_where_argo_cd_leaves_the_revision_alone() {
        let system = json!({
            "spec": {
                "source": { "targetRevision": REVISION },
                "ignoreDifferences": [
                    { "group": "argoproj.io", "kind": "Application", "jsonPointers": [PINNED_FIELD] }
                ],
                "syncPolicy": { "syncOptions": ["ApplyOutOfSyncOnly=true", "RespectIgnoreDifferences=true"] }
            },
            "status": { "sync": { "revision": REVISION } }
        });
        let apps = json!({ "spec": { "source": { "targetRevision": "main" } } });
        let target = target_of(&apps, &[system.clone(), apps.clone()]);
        assert_eq!(target.revision, "main");
        assert_eq!(target.synced, None);
        assert!(target.keeps_a_pin);
        let target = target_of(&system, std::slice::from_ref(&system));
        assert_eq!(target.revision, REVISION);
        assert_eq!(target.synced.as_deref(), Some(REVISION));
        assert!(target.keeps_a_pin);
        // Before the first build the record holds nothing at the
        // application's path: Argo CD's status then names the branch.
        let mut unbuilt = apps.clone();
        unbuilt["status"] = json!({
            "sync": { "revision": "main", "status": "Unknown" },
            "conditions": [{ "type": "ComparisonError" }]
        });
        assert_eq!(
            target_of(&unbuilt, std::slice::from_ref(&system)).synced,
            None
        );
        // With one applied before, that is what the cluster runs.
        unbuilt["status"]["history"] = json!([
            { "id": 0, "revision": "0000000000000000000000000000000000000000" },
            { "id": 1, "revision": REVISION }
        ]);
        assert_eq!(
            target_of(&unbuilt, std::slice::from_ref(&system))
                .synced
                .as_deref(),
            Some(REVISION)
        );
        // Without respecting it at sync, Argo CD would put the record's back.
        let mut ignored_only = system.clone();
        ignored_only["spec"]["syncPolicy"]["syncOptions"] = json!(["ApplyOutOfSyncOnly=true"]);
        assert!(!target_of(&apps, &[ignored_only, apps.clone()]).keeps_a_pin);
        assert!(!target_of(&apps, std::slice::from_ref(&apps)).keeps_a_pin);
    }
}
