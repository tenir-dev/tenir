// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! An agent's file, whole: what the
//! renderer writes into the agent's ConfigMap and the team's session driver
//! reads.
//!
//! The renderer builds each live version's actor template once, here, with
//! the types of [`tenir_record::agent`]; the driver creates exactly what the
//! file holds and builds none. Nothing else in Tenir builds a template, and
//! the name of one comes from [`ActorTemplate::name_for`] alone.
//!
//! Every template has a durable directory. Agent Substrate cannot suspend an
//! actor at `VOLUMES` fidelity that has none: its synchronous suspend fails
//! with `no durable-dir volumes found` and the actor ends `CRASHED`, as seen on a
//! cluster. An agent that keeps no files gets an empty one, at
//! [`SESSION_DIR`], so a template's volumes and mounts depend on `keep.files`
//! alone, and a session can move to any version that keeps the same
//! directories. The kept directories are sorted by path first, so two
//! versions that list the same ones in another order have the same volumes.

use serde_json::{Map, Value, json};
use tenir_record::agent::egress::{Effects, HostRule, Ports, ReplaceHeader};
use tenir_record::agent::file::{AGENT_LABEL, DATA_KEY};
use tenir_record::agent::template::{
    CONTAINER, Container, DataSource, DurableDir, ENV_CERT_FILE, ENV_PORT, EnvVar,
    GoldenSnapshotConfig, GoldenSnapshotMode, HttpGet, Limits, ResourceRequirements,
    SnapshotConfig, SnapshotFidelity, SystemInfo, TemplateMetadata, TrustBundle, Volume,
    VolumeMount, WakeupProbe, cpu_millicores, memory_bytes,
};
use tenir_record::agent::{
    ActorTemplate, AgentFile, EgressRule, SessionSettings, SessionVersion, TEAM_NAME_MAX,
    VersionTemplate, trial_caller,
};
use tenir_record::charter::{Charter, Credential};
use tenir_record::platform::PlacedAgent;
use tenir_record::values::WorkloadRef;
use tenir_record::workload::Workload;
use tenir_record::{Name, Validate};

pub use tenir_record::agent::template::{SESSION_DIR, TRUST_DIR, TRUST_VOLUME};

use super::workload::{credential_env, rule_hostnames, runs_namespace};
use super::{door, model_door, yaml};

/// The port an agent serves on: the router sends every request to port 80.
const PORT: u16 = 80;

/// How long the wakeup probe polls, in seconds: the probe is what Agent
/// Substrate's `ResumeActor` waits for, and the router gives up on a resume
/// at 9 s.
pub const WAKEUP_SECONDS: u32 = 30;

/// The port a host that an agent reaches is let through on.
const HOST_PORT: u16 = 443;

/// The directories a template keeps, in the order of their volumes: the
/// version's kept directories sorted by path, or [`SESSION_DIR`] when it
/// keeps none.
pub fn durable_dirs(version: &SessionVersion) -> Vec<String> {
    let mut dirs: Vec<String> = version
        .files
        .iter()
        .map(|f| f.as_str().to_owned())
        .collect();
    dirs.sort_unstable();
    dirs.dedup();
    if dirs.is_empty() {
        dirs.push(SESSION_DIR.to_owned());
    }
    dirs
}

/// The template of `version` of `agent`, in the atespace of `team`, with its
/// name. It is the only place that builds one.
///
/// `model` is the credential of the model the workload reaches, if it does.
/// When the credential names an environment variable, the template sets it to
/// the placeholder that a task's render gives it. The
/// variables are in one order, sorted by name, which the record's strict read
/// holds the file to.
pub fn actor_template(
    team: &Name,
    agent: &Name,
    version: &SessionVersion,
    model: Option<&Credential>,
) -> Result<ActorTemplate, String> {
    let ready = version.ready.as_ref().ok_or_else(|| {
        format!(
            "version {} names no ready path, and an agent's template always has a wakeup probe",
            version.name
        )
    })?;
    let cpu = cpu_millicores(&version.cpu).map_err(|e| format!("version {}: {e}", version.name))?;
    let memory =
        memory_bytes(&version.memory).map_err(|e| format!("version {}: {e}", version.name))?;
    let mut env = vec![
        EnvVar {
            name: ENV_PORT.to_owned(),
            value: PORT.to_string(),
        },
        EnvVar {
            name: ENV_CERT_FILE.to_owned(),
            value: format!("{TRUST_DIR}/bundle.pem"),
        },
    ];
    if let Some((name, value)) = model.and_then(credential_env) {
        env.push(EnvVar {
            name,
            value: value.to_owned(),
        });
    }
    env.sort_by(|a, b| a.name.cmp(&b.name));
    let dirs = durable_dirs(version);
    let mut volumes = Vec::new();
    let mut mounts = Vec::new();
    for (n, dir) in dirs.iter().enumerate() {
        volumes.push(Volume {
            name: format!("keep-{n}"),
            durable_dir: Some(DurableDir {}),
            system_info: None,
        });
        mounts.push(VolumeMount {
            name: format!("keep-{n}"),
            mount_path: dir.clone(),
        });
    }
    volumes.push(Volume {
        name: TRUST_VOLUME.to_owned(),
        durable_dir: None,
        system_info: Some(SystemInfo {
            data_sources: vec![DataSource {
                trust_bundle: TrustBundle {
                    names: vec![
                        "egress-mitm.ate.dev".to_owned(),
                        "system-roots.ate.dev".to_owned(),
                    ],
                    path: "bundle.pem".to_owned(),
                },
            }],
        }),
    });
    mounts.push(VolumeMount {
        name: TRUST_VOLUME.to_owned(),
        mount_path: TRUST_DIR.to_owned(),
    });
    let mut template = ActorTemplate {
        metadata: TemplateMetadata {
            atespace: team.as_str().to_owned(),
            name: String::new(),
        },
        containers: vec![Container {
            name: CONTAINER.to_owned(),
            image: version.image.as_str().to_owned(),
            env,
            wakeup_probe: WakeupProbe {
                http_get: HttpGet {
                    path: ready.as_str().to_owned(),
                    port: PORT,
                },
                timeout_seconds: WAKEUP_SECONDS,
            },
            volume_mounts: mounts,
        }],
        volumes,
        snapshot_config: SnapshotConfig {
            preferred_fidelity: SnapshotFidelity::Volumes,
            golden_snapshot_config: GoldenSnapshotConfig {
                mode: GoldenSnapshotMode::Disabled,
            },
        },
        resources: ResourceRequirements {
            limits: Limits {
                cpu_millicores: cpu,
                memory_bytes: memory,
            },
        },
    };
    template.metadata.name = template.name_for(agent);
    Ok(template)
}

/// The rules of every session's egress policy, from the workload's reach, in
/// one stable order.
///
/// * The model: an `https` rule for the credential's host, with the
///   credential put into its header from the team's Secret, the address that
///   a task's gateway gets for the same credential.
/// * `reach.hosts`: one `tlsPassthrough` rule on port 443.
///   The model's host is left out, as it is for a task.
/// * `reach.agents`: the door's rule, only when the workload names one:
///   no other actor carries a token for the door. The door's names then
///   leave the hosts' rule, as the model's host does.
/// * `reach.models`: the same rule for the door in front of models, with a
///   token for that door alone.
///
/// A task's tools are not rendered into its egress, and the record has no
/// tools for an agent, so there is nothing to add for them.
pub fn egress_rules(
    team: &Name,
    workload: &Workload,
    charter: &Charter,
) -> Result<Vec<EgressRule>, String> {
    egress_rules_with(team, workload, &[], charter)
}

/// The rules of [`egress_rules`], with the model credentials of the agent's
/// other live versions, `models`, beside the workload's own: a session stays
/// on the version it started on, and reaches the model that version was
/// accepted with while the version is live.
pub fn egress_rules_with(
    team: &Name,
    workload: &Workload,
    models: &[Name],
    charter: &Charter,
) -> Result<Vec<EgressRule>, String> {
    let reach = &workload.reach;
    let mut rules = Vec::new();
    let mut injected = Vec::new();
    let mut all: Vec<&Name> = reach.model.iter().chain(models).collect();
    all.sort();
    all.dedup();
    for model in all {
        let credential = charter.credential_of(model)?;
        injected.push(credential.host.as_str());
        rules.push(EgressRule::Https(HostRule {
            hostnames: rule_hostnames([credential.host.as_str()]),
            ports: None,
            effects: Some(Effects {
                replace_headers: vec![ReplaceHeader {
                    header: credential.header.clone(),
                    prefix: credential.prefix.clone(),
                    credential_uri: Some(format!(
                        "ate-secret://k8s.io/default/{}/{model}/{}",
                        runs_namespace(team),
                        credential.key
                    )),
                    actor_jwt: None,
                }],
            }),
        }));
    }
    let mut hosts: Vec<&str> = reach
        .hosts
        .iter()
        .map(|h| h.as_str())
        .filter(|h| !injected.contains(h))
        .filter(|h| reach.agents.is_empty() || !door::is_door_name(h))
        .filter(|h| reach.models.is_empty() || !model_door::is_workloads_name(h))
        .collect();
    hosts.sort_unstable();
    hosts.dedup();
    if !hosts.is_empty() {
        rules.push(EgressRule::TlsPassthrough(HostRule {
            hostnames: rule_hostnames(hosts.iter().copied()),
            ports: Some(Ports {
                all: None,
                numbers: vec![HOST_PORT],
            }),
            effects: None,
        }));
    }
    if !reach.agents.is_empty() {
        let rule = serde_json::from_value(door::egress_rule())
            .map_err(|e| format!("the door's egress rule: {e}"))?;
        rules.push(rule);
    }
    if !reach.models.is_empty() {
        let rule = serde_json::from_value(model_door::egress_rule())
            .map_err(|e| format!("the egress rule of the models' door: {e}"))?;
        rules.push(rule);
    }
    let mut keyed: Vec<(String, EgressRule)> = rules
        .into_iter()
        .map(|r| (serde_json::to_string(&r).expect("a rule is JSON"), r))
        .collect();
    keyed.sort_by(|a, b| a.0.cmp(&b.0));
    keyed.dedup_by(|a, b| a.0 == b.0);
    Ok(keyed.into_iter().map(|(_, r)| r).collect())
}

/// The file of one accepted agent: its settings, the template of each live
/// version, its egress rules, and the retire mark when `retire` is true. The
/// file is checked as the gate reads it, and an error is returned for a file
/// the gate would refuse.
///
/// `versions` are the live ones and `new_sessions` is the one that new
/// sessions get, as [`SessionSettings::of`] takes them.
pub fn agent_file(
    workload_ref: &WorkloadRef,
    workload: &Workload,
    versions: Vec<SessionVersion>,
    new_sessions: Name,
    charter: &Charter,
    retire: bool,
) -> Result<AgentFile, Vec<String>> {
    let models = vec![workload.reach.model.clone(); versions.len()];
    file_of(
        workload_ref,
        workload,
        versions.into_iter().zip(models).collect(),
        new_sessions,
        charter,
        retire,
    )
}

/// The file of [`agent_file`], where each live version reaches its own
/// model: its template sets that credential's variable, and the egress
/// rules hold every live version's model.
fn file_of(
    workload_ref: &WorkloadRef,
    workload: &Workload,
    versions: Vec<(SessionVersion, Option<Name>)>,
    new_sessions: Name,
    charter: &Charter,
    retire: bool,
) -> Result<AgentFile, Vec<String>> {
    let (team, agent) = (&workload_ref.team, &workload_ref.name);
    team_fits(team).map_err(|e| vec![e])?;
    let models: Vec<Option<Name>> = versions.iter().map(|(_, m)| m.clone()).collect();
    let settings = SessionSettings::of(
        workload,
        versions.into_iter().map(|(v, _)| v).collect(),
        new_sessions,
    )
    .map_err(|e| vec![e])?;
    let mut templates = Vec::new();
    for (version, model) in settings.versions.iter().zip(&models) {
        let model = match model {
            Some(model) => Some(charter.credential_of(model).map_err(|e| vec![e])?),
            None => None,
        };
        let template = actor_template(team, agent, version, model).map_err(|e| vec![e])?;
        templates.push(VersionTemplate {
            version: version.name.clone(),
            name: template.metadata.name.clone(),
            template,
        });
    }
    let others: Vec<Name> = models.into_iter().flatten().collect();
    let file = AgentFile {
        agent: agent.clone(),
        settings,
        templates,
        egress: egress_rules_with(team, workload, &others, charter).map_err(|e| vec![e])?,
        retire,
    };
    let errors = file.validate();
    if errors.is_empty() {
        Ok(file)
    } else {
        Err(errors.iter().map(ToString::to_string).collect())
    }
}

/// The file of a placed agent, from its placement entry and the charter
/// alone. Its live versions are the entry's own, the one new sessions get,
/// named by [`PlacedAgent::version_name`]; then its earlier versions, which
/// sessions may still be on; then its next version, placed beside to be
/// tried, which serves nobody. An entry with one version renders as it
/// always did. Placing an agent renders this, and so does placing it again.
///
/// While a next version is beside, the file lists the team's trial account
/// among the callers too: the session driver admits that account on a
/// candidate route of a file that names it, and on no serving route, so
/// the keeper's trial reaches the next version on its candidate route, and
/// no caller is served by it.
pub fn placed_agent_file(
    placed: &PlacedAgent,
    charter: &Charter,
) -> Result<AgentFile, Vec<String>> {
    let mut form = placed.form();
    let trial = || {
        trial_caller(&placed.workload.team).ok_or_else(|| {
            vec![format!(
                "the team {} has no runs namespace that is a name",
                placed.workload.team
            )]
        })
    };
    // A trial's entry, and an accepted agent's entry while it is tried
    // before it serves, serve nobody: the one caller is the team's trial
    // account, which the session driver admits on the candidate route of a
    // file that names it, and refuses on every serving route: so the version
    // is reached on the candidate route alone, by the trial's Job, and the
    // trial's Job reaches no other agent. Every other caller, the tenants'
    // sources among them, is refused on every route. The trial's Job names a
    // session, so an agent that serves per tenant is tried per session:
    // `per` reaches no template, so the version tried is the version served.
    if (placed.trial.is_some() || placed.trying)
        && let Some(serve) = form.serve.as_mut()
    {
        serve.callers = vec![trial()?];
        serve.tenants_from = Vec::new();
        serve.per = tenir_record::agent::Per::Session;
    } else if placed.next.is_some()
        && let Some(serve) = form.serve.as_mut()
    {
        let trial = trial()?;
        if !serve.callers.contains(&trial) {
            serve.callers.push(trial);
        }
    }
    let version = placed
        .version_name()
        .and_then(|v| SessionVersion::of(&form, v, placed.image.clone()))
        .map_err(|e| vec![e])?;
    let live = version.name.clone();
    let mut versions = vec![(version, placed.reach.model.clone())];
    for earlier in &placed.earlier {
        versions.push((
            SessionVersion {
                name: earlier.name.clone(),
                image: earlier.image.clone(),
                ready: earlier.ready.clone(),
                cpu: earlier.cpu.clone(),
                memory: earlier.memory.clone(),
                files: earlier.files.clone(),
            },
            earlier.model.clone(),
        ));
    }
    if let Some(next) = placed.next.as_deref() {
        let version = next
            .version_name()
            .and_then(|v| SessionVersion::of(&next.form(), v, next.image.clone()))
            .map_err(|e| vec![e])?;
        versions.push((version, next.reach.model.clone()));
    }
    file_of(&placed.workload, &form, versions, live, charter, false)
}

/// The going back of a placed agent, in `head`, to an earlier version of
/// `base` whose form `head`'s charter no longer renders as the template the
/// version recorded when it stopped serving new sessions: that template
/// never served, so such a form is a new version, placed beside and tried,
/// never served again at once. The gate's rules cannot render, so this one
/// lives with the renderer, and the gate's callers run it beside them.
pub fn back_faults(
    base: &tenir_record::Snapshot,
    head: &tenir_record::Snapshot,
) -> Vec<tenir_record::RecordError> {
    let mut faults = Vec::new();
    for (cluster, platform) in &head.platforms {
        let (Some(before), Some(charter)) =
            (base.platforms.get(cluster), head.charters.get(cluster))
        else {
            continue;
        };
        for (i, entry) in platform.agents.iter().enumerate() {
            let Some(was) = before.agents.iter().find(|a| a.workload == entry.workload) else {
                continue;
            };
            let Ok(name) = entry.version_name() else {
                continue;
            };
            if was.version_name().ok().as_ref() == Some(&name) {
                continue;
            }
            let Some(back) = was
                .earlier
                .iter()
                .find(|e| e.name == name && e.is_of(&entry.form()))
            else {
                continue;
            };
            let Some(recorded) = &back.template else {
                continue;
            };
            let alone = PlacedAgent {
                earlier: Vec::new(),
                next: None,
                ..entry.clone()
            };
            let rendered = placed_agent_file(&alone, charter)
                .ok()
                .and_then(|f| f.template_of(&name).map(|t| t.name.clone()));
            if rendered.as_ref() != Some(recorded) {
                faults.push(tenir_record::RecordError {
                    path: format!("platform/{cluster}/platform.yaml"),
                    field: format!("agents[{i}]"),
                    message: format!(
                        "places {} back on its earlier version {name}, whose form the charter now renders as {}, not as {recorded}, the template it served with: that template never served, so the form is a new version, placed beside and tried",
                        entry.workload,
                        rendered.unwrap_or_else(|| "no template".to_owned())
                    ),
                });
            }
        }
    }
    faults
}

/// A team's name that `tenir-runs-<team>` can be made of: a task's render
/// holds to the same limit.
fn team_fits(team: &Name) -> Result<(), String> {
    if team.as_str().len() > TEAM_NAME_MAX {
        return Err(format!(
            "the team's name is longer than {TEAM_NAME_MAX} characters, so its namespace's, tenir-runs-<team>, would be longer than 63"
        ));
    }
    Ok(())
}

/// The agent's ConfigMap: named after the agent, in the team's runs
/// namespace, labelled with the agent's name, holding the file as
/// `agent.yaml`.
pub fn config_map(team: &Name, file: &AgentFile) -> Result<Map<String, Value>, String> {
    team_fits(team)?;
    let text = serde_saphyr::to_string(file).map_err(|e| e.to_string())?;
    let Value::Object(object) = json!({
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": {
            "name": file.agent.as_str(),
            "namespace": runs_namespace(team),
            "labels": { AGENT_LABEL: file.agent.as_str() },
        },
        "data": { DATA_KEY: text },
    }) else {
        unreachable!("a ConfigMap is an object")
    };
    Ok(object)
}

/// The ConfigMap as the YAML document that goes into the record.
pub fn config_map_yaml(header: &str, team: &Name, file: &AgentFile) -> Result<Vec<u8>, String> {
    yaml::emit(header, &[config_map(team, file)?])
}
