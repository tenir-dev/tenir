// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! AX's objects follow the record. After a merge, the gateways and workspaces
//! under `platform/<cluster>/ax/` that AX lacks are created, a gateway whose
//! egress changed is brought to the record, and the gateways and workspaces
//! that no merged workload refers to are deleted. Only the atespaces of the
//! charter's teams are cleaned: people cannot reach AX, so everything there
//! is Tenir's.
//!
//! A workspace cannot change in place; a changed one comes under a new
//! name, and the old one goes once nothing refers to it. AX may refuse to
//! delete one that a task still uses, and the next sync tries again.

use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;

use serde_json::Value;
use tenir_ax::{AxApi, Credential, Gateway, Injection, Repository, TaskRef, Workspace};
use tenir_record::layout::{RecordPath, Tree};
use tenir_record::values::WorkloadRef;
use tenir_record::{Name, Snapshot};

/// What the record's `ax/` holds for a cluster.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Desired {
    pub gateways: Vec<Gateway>,
    pub workspaces: Vec<Workspace>,
}

/// What one sync did, and what it could not do.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct Synced {
    /// Gateways and workspaces created or brought to the record, as
    /// `<kind> <atespace>/<name>`.
    pub ensured: Vec<String>,
    pub deleted: Vec<String>,
    pub failed: Vec<String>,
}

impl Synced {
    pub fn is_empty(&self) -> bool {
        self.ensured.is_empty() && self.deleted.is_empty() && self.failed.is_empty()
    }
}

fn text<'a>(value: &'a Value, pointer: &str) -> &'a str {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// The objects under `platform/<cluster>/ax/`, read from AX's manifest
/// format, and what could not be read.
pub fn desired(record: &Snapshot, cluster: &Name) -> (Desired, Vec<String>) {
    let mut desired = Desired::default();
    let mut errors = Vec::new();
    for (path, bytes) in &record.files {
        let Ok(RecordPath::Generated {
            cluster: c,
            tree: Tree::Ax,
            ..
        }) = RecordPath::parse(path)
        else {
            continue;
        };
        if &c != cluster {
            continue;
        }
        let documents: Vec<Value> = match std::str::from_utf8(bytes)
            .map_err(|e| e.to_string())
            .and_then(|t| serde_saphyr::from_multiple(t).map_err(|e| e.to_string()))
        {
            Ok(documents) => documents,
            Err(e) => {
                errors.push(format!("{path}: {e}"));
                continue;
            }
        };
        for document in documents.into_iter().filter(|d| !d.is_null()) {
            let atespace = text(&document, "/metadata/atespace").to_owned();
            let name = text(&document, "/metadata/name").to_owned();
            if atespace.is_empty() || name.is_empty() {
                errors.push(format!("{path}: an object without an atespace and a name"));
                continue;
            }
            match text(&document, "/kind") {
                "Gateway" => match gateway(atespace, name, &document) {
                    Ok(gateway) => desired.gateways.push(gateway),
                    Err(e) => errors.push(format!("{path}: {e}")),
                },
                "Workspace" => desired
                    .workspaces
                    .push(workspace(atespace, name, &document)),
                other => errors.push(format!(
                    "{path}: {other:?} is not an object Tenir puts into AX"
                )),
            }
        }
    }
    (desired, errors)
}

fn gateway(atespace: String, name: String, document: &Value) -> Result<Gateway, String> {
    let mut gateway = Gateway {
        atespace,
        name,
        https_hosts: Vec::new(),
        injected: Vec::new(),
    };
    let rules = document.pointer("/spec/egress").and_then(Value::as_array);
    for rule in rules.into_iter().flatten() {
        let Some(https) = rule.get("https") else {
            continue;
        };
        let hosts: Vec<String> = https
            .get("hostnames")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        let headers = https
            .pointer("/effects/replaceHeaders")
            .and_then(Value::as_array);
        match headers {
            Some(headers) if !headers.is_empty() => {
                for host in &hosts {
                    for header in headers {
                        gateway.injected.push(Injection {
                            host: host.clone(),
                            header: text(header, "/header").to_owned(),
                            prefix: text(header, "/prefix").to_owned(),
                            credential: credential(header)?,
                        });
                    }
                }
            }
            _ => gateway.https_hosts.extend(hosts),
        }
    }
    Ok(gateway)
}

/// What one rendered header puts in: a token for the calling actor when it
/// names `actorJwt`, the door's rule for a task that calls agents, and a
/// secret's URI otherwise. Dropping the token here would leave the header
/// with neither, and Agent Substrate refuses such a rule. A token's source
/// with no life or no audience is an error here, not a zero or an empty
/// list sent on for Agent Substrate to refuse.
fn credential(header: &Value) -> Result<Credential, String> {
    let Some(jwt) = header.get("actorJwt") else {
        return Ok(Credential::Uri(text(header, "/credentialUri").to_owned()));
    };
    let audiences: Vec<String> = jwt
        .get("audiences")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    if audiences.is_empty() {
        return Err("a header's actorJwt names no audience".to_owned());
    }
    let expiration_seconds = jwt
        .get("expirationSeconds")
        .and_then(Value::as_i64)
        .ok_or("a header's actorJwt says no expirationSeconds")?;
    Ok(Credential::ActorToken {
        audiences,
        expiration_seconds,
    })
}

fn workspace(atespace: String, name: String, document: &Value) -> Workspace {
    let git = document
        .pointer("/spec/setup/git")
        .and_then(Value::as_array);
    Workspace {
        atespace,
        name,
        repositories: git
            .into_iter()
            .flatten()
            .map(|g| Repository {
                url: text(g, "/repo").to_owned(),
                reference: text(g, "/ref").to_owned(),
                dir: text(g, "/dir").to_owned(),
            })
            .collect(),
        files: document
            .pointer("/spec/setup/files")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|f| (text(f, "/path").to_owned(), text(f, "/content").to_owned()))
            .collect(),
    }
}

/// Brings AX to the record's `ax/` for `cluster`.
pub async fn sync(ax: &impl AxApi, record: &Snapshot, cluster: &Name) -> Synced {
    let (desired, errors) = desired(record, cluster);
    let read_whole = errors.is_empty();
    let mut synced = Synced {
        failed: errors,
        ..Synced::default()
    };
    for gateway in &desired.gateways {
        let what = format!("gateway {}/{}", gateway.atespace, gateway.name);
        match ax.gateway(&gateway.atespace, &gateway.name).await {
            Ok(Some(found)) if found == *gateway => continue,
            Ok(_) => {}
            Err(e) => {
                synced.failed.push(format!("{what}: {e}"));
                continue;
            }
        }
        match ax.ensure_gateway(gateway).await {
            Ok(()) => synced.ensured.push(what),
            Err(e) => synced.failed.push(format!("{what}: {e}")),
        }
    }
    let mut atespaces: BTreeSet<String> = record
        .charters
        .get(cluster)
        .map(|c| c.people.teams.keys().map(ToString::to_string).collect())
        .unwrap_or_default();
    atespaces.extend(desired.gateways.iter().map(|g| g.atespace.clone()));
    atespaces.extend(desired.workspaces.iter().map(|w| w.atespace.clone()));
    for workspace in &desired.workspaces {
        let what = format!("workspace {}/{}", workspace.atespace, workspace.name);
        match ax.list_workspaces(&workspace.atespace).await {
            Ok(names) if names.contains(&workspace.name) => continue,
            Ok(_) => {}
            Err(e) => {
                synced.failed.push(format!("{what}: {e}"));
                continue;
            }
        }
        match ax.ensure_workspace(workspace).await {
            Ok(()) => synced.ensured.push(what),
            Err(e) => synced.failed.push(format!("{what}: {e}")),
        }
    }
    // A record whose ax/ cannot be read whole deletes nothing: a gateway it
    // could not read would read as one no workload refers to.
    if !read_whole {
        return synced;
    }
    let gateways: BTreeSet<(&str, &str)> = desired
        .gateways
        .iter()
        .map(|g| (g.atespace.as_str(), g.name.as_str()))
        .collect();
    let workspaces: BTreeSet<(&str, &str)> = desired
        .workspaces
        .iter()
        .map(|w| (w.atespace.as_str(), w.name.as_str()))
        .collect();
    for atespace in &atespaces {
        match ax.list_gateways(atespace).await {
            Ok(names) => {
                for name in names {
                    if gateways.contains(&(atespace.as_str(), name.as_str())) {
                        continue;
                    }
                    let what = format!("gateway {atespace}/{name}");
                    match ax.delete_gateway(atespace, &name).await {
                        Ok(()) => synced.deleted.push(what),
                        Err(e) => synced.failed.push(format!("{what}: {e}")),
                    }
                }
            }
            Err(e) => synced.failed.push(format!("gateways in {atespace}: {e}")),
        }
        match ax.list_workspaces(atespace).await {
            Ok(names) => {
                for name in names {
                    if workspaces.contains(&(atespace.as_str(), name.as_str())) {
                        continue;
                    }
                    let what = format!("workspace {atespace}/{name}");
                    match ax.delete_workspace(atespace, &name).await {
                        Ok(()) => synced.deleted.push(what),
                        Err(e) => synced.failed.push(format!("{what}: {e}")),
                    }
                }
            }
            Err(e) => synced.failed.push(format!("workspaces in {atespace}: {e}")),
        }
    }
    synced
}

/// Deletes the tasks of runs whose drivers are gone: every run task of the
/// `idle` workloads, which have no run Job that lives. A driver deletes its
/// own task as it ends, so a task left behind is one whose driver was
/// killed, and it would keep its reach.
pub async fn sweep(ax: &impl AxApi, idle: &[WorkloadRef]) -> Synced {
    let mut synced = Synced::default();
    for w in idle {
        match ax.list_tasks(w.team.as_str()).await {
            Ok(names) => {
                for name in names
                    .into_iter()
                    .filter(|n| crate::run::is_run_task(w.name.as_str(), n))
                {
                    let what = format!("task {}/{name}", w.team);
                    let task = TaskRef {
                        atespace: w.team.to_string(),
                        name,
                    };
                    match ax.delete_task(&task).await {
                        Ok(()) => synced.deleted.push(what),
                        Err(e) => synced.failed.push(format!("{what}: {e}")),
                    }
                }
            }
            Err(e) => synced.failed.push(format!("tasks in {}: {e}", w.team)),
        }
    }
    synced
}

/// What the keeper holds to sync AX, as an object it can keep without
/// knowing the adapter's type.
pub trait AxSync: Send + Sync {
    fn sync<'a>(
        &'a self,
        record: &'a Snapshot,
        cluster: &'a Name,
    ) -> Pin<Box<dyn Future<Output = Synced> + Send + 'a>>;

    /// Deletes the tasks the `idle` workloads' killed runs left: see
    /// [`sweep`].
    fn sweep<'a>(
        &'a self,
        _record: &'a Snapshot,
        _cluster: &'a Name,
        _idle: &'a [WorkloadRef],
    ) -> Pin<Box<dyn Future<Output = Synced> + Send + 'a>> {
        Box::pin(async { Synced::default() })
    }
}

/// AX at an address, reached on each sync once the platform has AX, so a
/// keeper on a cluster still being built does not keep failing to reach it.
pub struct AxAt(pub String);

impl AxSync for AxAt {
    fn sync<'a>(
        &'a self,
        record: &'a Snapshot,
        cluster: &'a Name,
    ) -> Pin<Box<dyn Future<Output = Synced> + Send + 'a>> {
        Box::pin(async move {
            let has_ax = record.platforms.get(cluster).is_some_and(|p| {
                p.components
                    .iter()
                    .any(|c| c.pack.as_str() == "ax" && c.change.is_none())
            });
            if !has_ax {
                return Synced::default();
            }
            match tenir_ax::Ax::connect(&self.0).await {
                Ok(ax) => sync(&ax, record, cluster).await,
                Err(e) => Synced {
                    failed: vec![format!("reaching AX at {}: {e}", self.0)],
                    ..Synced::default()
                },
            }
        })
    }

    fn sweep<'a>(
        &'a self,
        _record: &'a Snapshot,
        _cluster: &'a Name,
        idle: &'a [WorkloadRef],
    ) -> Pin<Box<dyn Future<Output = Synced> + Send + 'a>> {
        Box::pin(async move {
            if idle.is_empty() {
                return Synced::default();
            }
            match tenir_ax::Ax::connect(&self.0).await {
                Ok(ax) => sweep(&ax, idle).await,
                Err(e) => Synced {
                    failed: vec![format!("reaching AX at {}: {e}", self.0)],
                    ..Synced::default()
                },
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_rendered_gateway_and_workspace() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/trees/materialised");
        let (record, errors) = Snapshot::from_dir(&root).unwrap();
        assert!(errors.is_empty(), "{errors:#?}");
        let (desired, errors) = desired(&record, &Name::new("lab").unwrap());
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(desired.gateways.len(), 2);
        let notes = desired
            .gateways
            .iter()
            .find(|g| g.name == "release-notes")
            .unwrap();
        assert_eq!(notes.atespace, "growth");
        assert_eq!(notes.https_hosts, ["api.github.com", "github.com"]);
        assert_eq!(notes.injected.len(), 1);
        assert_eq!(notes.injected[0].host, "api.openai.com");
        assert_eq!(notes.injected[0].prefix, "Bearer ");
        assert_eq!(
            notes.injected[0].credential,
            Credential::Uri(
                "ate-secret://k8s.io/default/tenir-runs-growth/growth-openai/token".into()
            )
        );
        assert_eq!(desired.workspaces.len(), 1);
        assert_eq!(
            desired.workspaces[0].repositories[0].url,
            "https://github.com/acme/app.git"
        );
        assert_eq!(desired.workspaces[0].repositories[0].dir, "app");
    }
    /// The door's rule, as a task that names `reach.agents` renders it,
    /// reaches AX with its token: one injection for each of the door's
    /// names, each a token for the calling actor and no secret.
    #[test]
    fn the_door_s_rule_keeps_its_token_for_the_calling_actor() {
        use tenir_packs::render::door;

        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/trees/materialised");
        let (mut record, errors) = Snapshot::from_dir(&root).unwrap();
        assert!(errors.is_empty(), "{errors:#?}");
        let gateway = serde_json::json!({
            "apiVersion": "ax.io/v1alpha1",
            "kind": "Gateway",
            "metadata": { "name": "caller", "atespace": "growth" },
            "spec": { "egress": [
                { "https": { "hostnames": ["api.github.com"] } },
                door::egress_rule(),
            ] },
        });
        record.files.insert(
            "platform/lab/ax/gateways/growth-caller.yaml".into(),
            gateway.to_string().into_bytes(),
        );
        let (desired, errors) = desired(&record, &Name::new("lab").unwrap());
        assert!(errors.is_empty(), "{errors:?}");
        let caller = desired
            .gateways
            .iter()
            .find(|g| g.name == "caller")
            .unwrap();
        assert_eq!(caller.https_hosts, ["api.github.com"]);
        let token = Credential::ActorToken {
            audiences: vec![door::AUDIENCE.to_owned()],
            expiration_seconds: i64::from(door::ACTOR_TOKEN_SECONDS),
        };
        let full = format!("{}.cluster.local", door::HOST);
        let hosts: Vec<(&str, &str, &str, &Credential)> = caller
            .injected
            .iter()
            .map(|i| {
                (
                    i.host.as_str(),
                    i.header.as_str(),
                    i.prefix.as_str(),
                    &i.credential,
                )
            })
            .collect();
        assert_eq!(
            hosts,
            [
                (door::HOST, "Authorization", "Bearer ", &token),
                (full.as_str(), "Authorization", "Bearer ", &token),
            ]
        );
    }
    /// A token's source with no life is an error that names the file, and
    /// the gateway is not put into AX with a zero in its place.
    #[test]
    fn a_token_with_no_life_is_an_error_not_a_zero() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/trees/materialised");
        let (mut record, errors) = Snapshot::from_dir(&root).unwrap();
        assert!(errors.is_empty(), "{errors:#?}");
        let mut rule = tenir_packs::render::door::egress_rule();
        rule["https"]["effects"]["replaceHeaders"][0]["actorJwt"]
            .as_object_mut()
            .unwrap()
            .remove("expirationSeconds");
        let gateway = serde_json::json!({
            "apiVersion": "ax.io/v1alpha1",
            "kind": "Gateway",
            "metadata": { "name": "caller", "atespace": "growth" },
            "spec": { "egress": [rule] },
        });
        let path = "platform/lab/ax/gateways/growth-caller.yaml";
        record
            .files
            .insert(path.into(), gateway.to_string().into_bytes());
        let (desired, errors) = desired(&record, &Name::new("lab").unwrap());
        assert!(
            errors
                .iter()
                .any(|e| e.starts_with(path) && e.contains("expirationSeconds")),
            "{errors:?}"
        );
        assert!(desired.gateways.iter().all(|g| g.name != "caller"));
    }
}
