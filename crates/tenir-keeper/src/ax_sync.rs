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
    let (desired, errors, _) = read(record, cluster);
    (desired, errors)
}

/// What a sync keeps in AX as it is, since a file of the record that names
/// it cannot be read: a gateway or a workspace read as one no workload
/// refers to would be deleted.
#[derive(Debug, Default)]
struct Held {
    /// A file that cannot be read and whose path names nothing that can be
    /// held alone: nothing is deleted.
    all: Vec<String>,
    /// Gateways, by atespace and name, with the file that names each.
    gateways: Vec<(String, String, String)>,
    /// Workspaces, by atespace and the workload whose name begins theirs
    /// (`<workload>-<hash>`), with the file that names each.
    workspaces: Vec<(String, String, String)>,
}

impl Held {
    /// Holds back what the unreadable file at `path` names: its path is
    /// `gateways/<team>-<workload>.yaml` or `workspaces/<team>-<workload>.yaml`
    /// under `ax/`, and `teams` are the charter's. A path that does not say
    /// it, or that two teams could begin, holds everything.
    fn hold(&mut self, path: &str, file: &str, teams: &[String]) {
        let named = |dir: &str| {
            let stem = file.strip_prefix(dir)?.strip_suffix(".yaml")?;
            let mut owners = teams.iter().filter_map(|team| {
                let workload = stem.strip_prefix(team.as_str())?.strip_prefix('-')?;
                (!workload.is_empty() && !workload.contains('/'))
                    .then(|| (team.clone(), workload.to_owned()))
            });
            let one = owners.next()?;
            owners.next().is_none().then_some(one)
        };
        if let Some((team, workload)) = named("gateways/") {
            self.gateways.push((team, workload, path.to_owned()));
        } else if let Some((team, workload)) = named("workspaces/") {
            self.workspaces.push((team, workload, path.to_owned()));
        } else {
            self.all.push(path.to_owned());
        }
    }

    fn gateway(&self, atespace: &str, name: &str) -> Option<&str> {
        self.gateways
            .iter()
            .find(|(a, n, _)| a == atespace && n == name)
            .map(|(_, _, path)| path.as_str())
    }

    fn workspace(&self, atespace: &str, name: &str) -> Option<&str> {
        self.workspaces
            .iter()
            .find(|(a, w, _)| {
                a == atespace
                    && name
                        .strip_prefix(w.as_str())
                        .is_some_and(|rest| rest.starts_with('-'))
            })
            .map(|(_, _, path)| path.as_str())
    }
}

/// [`desired`], with what a sync holds back for the files it could not read.
fn read(record: &Snapshot, cluster: &Name) -> (Desired, Vec<String>, Held) {
    let mut desired = Desired::default();
    let mut errors = Vec::new();
    let mut held = Held::default();
    let teams: Vec<String> = record
        .charters
        .get(cluster)
        .map(|c| c.people.teams.keys().map(ToString::to_string).collect())
        .unwrap_or_default();
    for (path, bytes) in &record.files {
        let Ok(RecordPath::Generated {
            cluster: c,
            tree: Tree::Ax,
            file,
        }) = RecordPath::parse(path)
        else {
            continue;
        };
        if &c != cluster {
            continue;
        }
        let before = errors.len();
        read_file(path, bytes, &mut desired, &mut errors);
        if errors.len() > before {
            held.hold(path, file.as_str(), &teams);
        }
    }
    (desired, errors, held)
}

/// The objects of one file under `ax/`, into `desired`, and what of it
/// could not be read, into `errors`.
fn read_file(path: &str, bytes: &[u8], desired: &mut Desired, errors: &mut Vec<String>) {
    {
        let documents: Vec<Value> = match std::str::from_utf8(bytes)
            .map_err(|e| e.to_string())
            .and_then(|t| serde_saphyr::from_multiple(t).map_err(|e| e.to_string()))
        {
            Ok(documents) => documents,
            Err(e) => {
                errors.push(format!("{path}: {e}"));
                return;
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
    let (desired, errors, held) = read(record, cluster);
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
    // What a file that cannot be read names is kept as it is, and said; a
    // file whose path names nothing that can be kept alone keeps everything.
    if !held.all.is_empty() {
        synced.failed.push(format!(
            "nothing deleted from AX: {} cannot be read, and its path names no gateway or workspace of a team that can be kept alone",
            held.all.join(", ")
        ));
        return synced;
    }
    for (atespace, name, path) in &held.gateways {
        synced.failed.push(format!(
            "gateway {atespace}/{name} kept in AX as it is: {path} cannot be read"
        ));
    }
    for (atespace, workload, path) in &held.workspaces {
        synced.failed.push(format!(
            "workspaces {atespace}/{workload}-* kept in AX as they are: {path} cannot be read"
        ));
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
                    if gateways.contains(&(atespace.as_str(), name.as_str()))
                        || held.gateway(atespace, &name).is_some()
                    {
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
                    if workspaces.contains(&(atespace.as_str(), name.as_str()))
                        || held.workspace(atespace, &name).is_some()
                    {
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
    /// A token's source with no audience is an error that names the file,
    /// and the gateway is not put into AX with an empty list in its place.
    #[test]
    fn a_token_with_no_audience_is_an_error_not_an_empty_list() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/trees/materialised");
        let (mut record, errors) = Snapshot::from_dir(&root).unwrap();
        assert!(errors.is_empty(), "{errors:#?}");
        let mut rule = tenir_packs::render::door::egress_rule();
        rule["https"]["effects"]["replaceHeaders"][0]["actorJwt"]["audiences"] =
            serde_json::json!([]);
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
                .any(|e| e.starts_with(path) && e.contains("names no audience")),
            "{errors:?}"
        );
        assert!(desired.gateways.iter().all(|g| g.name != "caller"));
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
    /// AX with gateways and workspaces, by atespace and name. A gateway it
    /// holds reads as asked, so a sync ensures nothing that is there.
    #[derive(Default)]
    struct Fake {
        gateways: std::sync::Mutex<Vec<(String, String)>>,
        workspaces: std::sync::Mutex<Vec<(String, String)>>,
    }

    impl AxApi for Fake {
        async fn ensure_gateway(&self, g: &Gateway) -> Result<(), tenir_ax::Error> {
            let mut held = self.gateways.lock().unwrap();
            if !held.iter().any(|(a, n)| *a == g.atespace && *n == g.name) {
                held.push((g.atespace.clone(), g.name.clone()));
            }
            Ok(())
        }
        async fn gateway(&self, _: &str, _: &str) -> Result<Option<Gateway>, tenir_ax::Error> {
            Ok(None)
        }
        async fn list_gateways(&self, atespace: &str) -> Result<Vec<String>, tenir_ax::Error> {
            Ok(names(&self.gateways, atespace))
        }
        async fn list_workspaces(&self, atespace: &str) -> Result<Vec<String>, tenir_ax::Error> {
            Ok(names(&self.workspaces, atespace))
        }
        async fn ensure_workspace(&self, w: &Workspace) -> Result<(), tenir_ax::Error> {
            let mut held = self.workspaces.lock().unwrap();
            if !held.iter().any(|(a, n)| *a == w.atespace && *n == w.name) {
                held.push((w.atespace.clone(), w.name.clone()));
            }
            Ok(())
        }
        async fn create_task(&self, _: &tenir_ax::Task) -> Result<TaskRef, tenir_ax::Error> {
            Err(tenir_ax::Error::Unavailable("no tasks here".into()))
        }
        async fn resume_task(&self, _: &TaskRef) -> Result<(), tenir_ax::Error> {
            Ok(())
        }
        async fn task(&self, _: &TaskRef) -> Result<tenir_ax::TaskStatus, tenir_ax::Error> {
            Err(tenir_ax::Error::Unavailable("no tasks here".into()))
        }
        async fn list_tasks(&self, _: &str) -> Result<Vec<String>, tenir_ax::Error> {
            Ok(Vec::new())
        }
        async fn delete_task(&self, _: &TaskRef) -> Result<(), tenir_ax::Error> {
            Ok(())
        }
        async fn delete_workspace(
            &self,
            atespace: &str,
            name: &str,
        ) -> Result<(), tenir_ax::Error> {
            self.workspaces
                .lock()
                .unwrap()
                .retain(|(a, n)| !(a == atespace && n == name));
            Ok(())
        }
        async fn delete_gateway(&self, atespace: &str, name: &str) -> Result<(), tenir_ax::Error> {
            self.gateways
                .lock()
                .unwrap()
                .retain(|(a, n)| !(a == atespace && n == name));
            Ok(())
        }
    }

    fn names(held: &std::sync::Mutex<Vec<(String, String)>>, atespace: &str) -> Vec<String> {
        held.lock()
            .unwrap()
            .iter()
            .filter(|(a, _)| a == atespace)
            .map(|(_, n)| n.clone())
            .collect()
    }

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(a, n)| ((*a).to_owned(), (*n).to_owned()))
            .collect()
    }

    /// The materialised tree's record, with AX holding its objects and a
    /// retired task's and caller's beside them, and `files` added.
    fn with_files(files: &[(&str, &str)]) -> (Snapshot, Fake) {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/trees/materialised");
        let (mut record, errors) = Snapshot::from_dir(&root).unwrap();
        assert!(errors.is_empty(), "{errors:#?}");
        for (path, text) in files {
            record
                .files
                .insert((*path).to_owned(), text.as_bytes().to_vec());
        }
        let (desired, _) = desired(&record, &Name::new("lab").unwrap());
        let ax = Fake::default();
        {
            let mut gateways = ax.gateways.lock().unwrap();
            gateways.extend(
                desired
                    .gateways
                    .iter()
                    .map(|g| (g.atespace.clone(), g.name.clone())),
            );
            gateways.extend(pairs(&[("growth", "retired"), ("growth", "caller")]));
            let mut workspaces = ax.workspaces.lock().unwrap();
            workspaces.extend(
                desired
                    .workspaces
                    .iter()
                    .map(|w| (w.atespace.clone(), w.name.clone())),
            );
            workspaces.extend(pairs(&[
                ("growth", "retired-0a1b2c3d4e"),
                ("growth", "caller-0a1b2c3d4e"),
            ]));
        }
        (record, ax)
    }

    /// A file that cannot be read holds back what its path names, its
    /// gateway and its workspaces, and nothing else: a retired task's go,
    /// and one line says what was kept and why.
    #[tokio::test]
    async fn an_unreadable_file_holds_back_what_it_names_alone() {
        let (record, ax) = with_files(&[
            (
                "platform/lab/ax/gateways/growth-caller.yaml",
                ": not yaml [",
            ),
            (
                "platform/lab/ax/workspaces/growth-caller.yaml",
                ": not yaml [",
            ),
        ]);
        let synced = sync(&ax, &record, &Name::new("lab").unwrap()).await;
        let gateways = names(&ax.gateways, "growth");
        let workspaces = names(&ax.workspaces, "growth");
        assert!(gateways.contains(&"caller".to_owned()), "{gateways:?}");
        assert!(!gateways.contains(&"retired".to_owned()), "{gateways:?}");
        assert!(
            workspaces.contains(&"caller-0a1b2c3d4e".to_owned()),
            "{workspaces:?}"
        );
        assert!(
            !workspaces.contains(&"retired-0a1b2c3d4e".to_owned()),
            "{workspaces:?}"
        );
        assert!(
            synced
                .deleted
                .contains(&"gateway growth/retired".to_owned()),
            "{synced:?}"
        );
        assert!(
            synced
                .failed
                .iter()
                .any(|f| f.starts_with("gateway growth/caller kept in AX")
                    && f.contains("platform/lab/ax/gateways/growth-caller.yaml cannot be read")),
            "{synced:?}"
        );
        assert!(
            synced
                .failed
                .iter()
                .any(|f| f.starts_with("workspaces growth/caller-* kept in AX")),
            "{synced:?}"
        );
    }

    /// A file whose path names nothing that can be held alone holds
    /// everything back, and says so.
    #[tokio::test]
    async fn an_unreadable_file_that_names_nothing_holds_everything() {
        let (record, ax) = with_files(&[("platform/lab/ax/notes.yaml", ": not yaml [")]);
        let synced = sync(&ax, &record, &Name::new("lab").unwrap()).await;
        assert!(synced.deleted.is_empty(), "{synced:?}");
        assert!(names(&ax.gateways, "growth").contains(&"retired".to_owned()));
        assert!(
            synced.failed.iter().any(|f| f
                .starts_with("nothing deleted from AX: platform/lab/ax/notes.yaml cannot be read")),
            "{synced:?}"
        );
    }
}
