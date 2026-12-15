// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The agent's file: `agent.yaml` in the agent's ConfigMap.
//! `tenir-packs` renders it and the team's session driver reads it, so
//! both compile against this one type.
//!
//! ```yaml
//! agent: release-helper
//! settings: { per: session, … }   # SessionSettings
//! templates:
//!   - version: v7c1d09aa
//!     name: release-helper-1a2b3c4d
//!     template: { metadata: { atespace: growth, name: release-helper-1a2b3c4d }, … }
//! egress:
//!   - https: { hostnames: [api.openai.com], … }
//! retire: true                    # only when the agent is retiring
//! ```
//!
//! # Two ways of reading it
//!
//! * **Strict**: [`AgentFile::read`], or [`crate::from_yaml`] with this type.
//!   The renderer, the gate and the tests read this way. Any fault in any
//!   template refuses the whole file, and so does any fault in the checks of
//!   [`AgentFile`]'s [`Validate`] (a template against its version, and so on).
//! * **The driver's**: [`AgentFile::read_for_driver`]. It returns a
//!   [`DriverFile`] with a verdict for each version in `settings.versions`:
//!   the usable template, or the reasons that version cannot be used. A
//!   template that cannot be read whole (a field, a value or a shape this
//!   release does not know), or whose name differs from the one worked out
//!   again from its content, or that breaks a rule needing neither the
//!   charter nor the version (its environment, limits above zero), costs that
//!   version alone. The driver creates nothing for it and serves the others.
//!
//! In both, the parts outside the templates are judged the same: at the top
//! of the file and in `settings`, a field this release does not know is
//! ignored, so a driver one release behind the renderer still reads the file
//! while a release rolls. The egress rules are strict and fail the whole file:
//! ignoring an unknown effect would let a session reach more than the record
//! said. Inside a template every type refuses an unknown field, because the
//! driver must create exactly what was rendered.

use serde::{Deserialize, Serialize};

use super::egress::EgressRule;
use super::template::{
    AGENT_PORT, ActorTemplate, CONTAINER, CREDENTIAL_PLACEHOLDER, ENV_CERT_FILE, ENV_PORT, EnvVar,
    MEMORY_BYTES_MIN, SESSION_DIR, TRUST_DIR, TRUST_VOLUME, cert_file, cpu_millicores,
    memory_bytes,
};
use super::{AGENT_NAME_MAX, SessionSettings, SessionVersion, TASK_TEMPLATE_END};
use crate::name::Name;
use crate::parse::{Errors, FieldError, Validate, yaml_value};

/// The label that marks a ConfigMap as an agent's, with the agent's name.
/// The renderer writes it and the driver lists by it.
pub const AGENT_LABEL: &str = "tenir.dev/agent";

/// The key of the ConfigMap that holds the agent's file.
pub const DATA_KEY: &str = "agent.yaml";

/// What `agent.yaml` holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentFile {
    /// The agent's name, equal to the ConfigMap's label.
    pub agent: Name,
    pub settings: SessionSettings,
    /// One for each live version.
    pub templates: Vec<VersionTemplate>,
    /// The rules of every session's egress policy.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub egress: Vec<EgressRule>,
    /// The agent is being retired. Absent or false when it is not.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub retire: bool,
}

/// The template of one live version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct VersionTemplate {
    /// The version's name, as in `settings.versions`.
    pub version: Name,
    /// The template's name: `<agent>-<8 hex>`.
    pub name: String,
    pub template: ActorTemplate,
}

impl AgentFile {
    /// The strict read, for the renderer, the gate and tests: one fault
    /// anywhere refuses the whole file. See the module's text.
    pub fn read(text: &str) -> Result<Self, Vec<FieldError>> {
        crate::from_yaml(text)
    }

    /// The driver's read: the parts outside the templates are judged as in
    /// [`AgentFile::read`] (a fault there refuses the file), and each
    /// version's template is read on its own and whole. A template that
    /// cannot be read, or whose name differs from the one worked out again
    /// from its content, costs that version alone: its [`DriverVersion`]
    /// holds the reasons instead of the template.
    ///
    /// It runs the rules of a template that need neither the charter nor the
    /// version: the environment's (`PORT` and `SSL_CERT_FILE` with their
    /// values, at most one more variable, which holds the placeholder and
    /// never a key) and limits above zero. A template that breaks one costs
    /// its version alone, as one that cannot be read does.
    ///
    /// The driver's read does not run the checks of a template against its
    /// version (image, kept directories, limits, ready path): the driver
    /// creates what the file holds, takes what a version keeps, runs and may
    /// use from its template, and the renderer and the gate have already held
    /// the template to its version.
    pub fn read_for_driver(text: &str) -> Result<DriverFile, Vec<FieldError>> {
        let value = yaml_value(text).map_err(|e| vec![e])?;
        let raw: RawFile = serde_path_to_error::deserialize(value).map_err(|e| {
            let field = e.path().to_string();
            let field = if field == "." { String::new() } else { field };
            vec![FieldError::new(field, e.inner().to_string())]
        })?;
        let mut errors = Errors::default();
        check_outside(&raw.agent, &raw.settings, &raw.egress, &mut errors);
        let errors = errors.into_vec();
        if !errors.is_empty() {
            return Err(errors);
        }

        let mut versions = Vec::new();
        for (j, v) in raw.settings.versions.iter().enumerate() {
            let entries: Vec<usize> = (0..raw.templates.len())
                .filter(|i| version_of(&raw.templates[*i]) == Some(v.name.as_str()))
                .collect();
            let (name, template) = match entries.as_slice() {
                [] => (
                    None,
                    Err(vec![FieldError::new(
                        format!("settings.versions[{j}]"),
                        format!("{} has no template", v.name),
                    )]),
                ),
                [i] => (
                    name_of(&raw.templates[*i]).map(str::to_owned),
                    read_entry(&raw.agent, *i, &raw.templates[*i]),
                ),
                [_, second, ..] => (
                    None,
                    Err(vec![FieldError::new(
                        format!("templates[{second}].version"),
                        format!("{} has more than one template", v.name),
                    )]),
                ),
            };
            versions.push(DriverVersion {
                version: v.name.clone(),
                name,
                template,
            });
        }
        let stray = raw
            .templates
            .iter()
            .enumerate()
            .filter(|(_, t)| {
                !version_of(t)
                    .is_some_and(|n| raw.settings.versions.iter().any(|v| v.name.as_str() == n))
            })
            .map(|(i, _)| {
                FieldError::new(
                    format!("templates[{i}]"),
                    "is for no version in settings.versions: ignored",
                )
            })
            .collect();
        Ok(DriverFile {
            agent: raw.agent,
            settings: raw.settings,
            egress: raw.egress,
            retire: raw.retire,
            versions,
            stray,
        })
    }

    /// The template of `version`, if the file holds one.
    pub fn template_of(&self, version: &Name) -> Option<&VersionTemplate> {
        self.templates.iter().find(|t| &t.version == version)
    }
}

/// The file as the driver first reads it: every template still a plain
/// value, to be read one by one.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawFile {
    agent: Name,
    settings: SessionSettings,
    templates: Vec<serde_json::Value>,
    #[serde(default)]
    egress: Vec<EgressRule>,
    #[serde(default)]
    retire: bool,
}

/// The version that a template entry names, if it names one.
fn version_of(entry: &serde_json::Value) -> Option<&str> {
    entry.get("version")?.as_str()
}

/// The template's name that an entry gives, if it gives one.
fn name_of(entry: &serde_json::Value) -> Option<&str> {
    entry.get("name")?.as_str()
}

/// One template entry, read whole and checked against its own content. `i`
/// is its place in `templates`.
fn read_entry(
    agent: &Name,
    i: usize,
    entry: &serde_json::Value,
) -> Result<VersionTemplate, Vec<FieldError>> {
    let at = format!("templates[{i}]");
    let t: VersionTemplate = serde_path_to_error::deserialize(entry.clone()).map_err(|e| {
        let path = e.path().to_string();
        let field = if path == "." {
            at.clone()
        } else {
            format!("{at}.{path}")
        };
        vec![FieldError::new(field, e.inner().to_string())]
    })?;
    let mut errors = Errors::default();
    check_names(agent, i, &t, &mut errors);
    check_own_rules(&t.template, &format!("{at}.template"), &mut errors);
    let mut errors = errors.into_vec();
    errors.extend(t.template.bound_errors(&format!("{at}.template")));
    if errors.is_empty() {
        Ok(t)
    } else {
        Err(errors)
    }
}

/// What the driver got from a file: everything outside the templates, and a
/// verdict for each version.
#[derive(Debug, Clone, PartialEq)]
pub struct DriverFile {
    pub agent: Name,
    pub settings: SessionSettings,
    pub egress: Vec<EgressRule>,
    pub retire: bool,
    /// One for each version in `settings.versions`, in its order.
    pub versions: Vec<DriverVersion>,
    /// Template entries that name no version of `settings.versions`, or no
    /// readable one. They cost nothing; the driver may write an Event.
    pub stray: Vec<FieldError>,
}

/// The verdict on one version's template.
#[derive(Debug, Clone, PartialEq)]
pub struct DriverVersion {
    pub version: Name,
    /// The template's name as the version's entry gives it, usable or not,
    /// so that a report can name the template. None when the version has no
    /// entry, more than one, or an entry without a name.
    pub name: Option<String>,
    /// The usable template, or why this version cannot be used. Each error's
    /// field is a path in the file.
    pub template: Result<VersionTemplate, Vec<FieldError>>,
}

impl DriverFile {
    /// The usable template of `version`.
    pub fn usable(&self, version: &Name) -> Option<&VersionTemplate> {
        self.versions
            .iter()
            .find(|v| &v.version == version)?
            .template
            .as_ref()
            .ok()
    }
}

/// What is wrong outside the templates, in the strict read and the driver's
/// alike.
fn check_outside(
    agent: &Name,
    settings: &SessionSettings,
    egress: &[EgressRule],
    errors: &mut Errors,
) {
    for e in settings.validate() {
        errors.push(format!("settings.{}", e.field), e.message);
    }
    if agent.as_str().ends_with(TASK_TEMPLATE_END) {
        errors.push(
            "agent",
            format!(
                "an agent's name does not end in '{TASK_TEMPLATE_END}': a task's template in the same atespace is named that way, and the driver would take it for the agent's"
            ),
        );
    }
    if agent.as_str().contains("--") || agent.as_str().len() > AGENT_NAME_MAX {
        errors.push(
            "agent",
            format!(
                "an agent's name has no '--' and at most {AGENT_NAME_MAX} characters, so that its sessions' actors have names"
            ),
        );
    }
    for (j, v) in settings.versions.iter().enumerate() {
        if v.ready.is_none() {
            errors.push(
                format!("settings.versions[{j}].ready"),
                "name the ready path: an agent's template always has a wakeup probe",
            );
        }
    }
    for (i, rule) in egress.iter().enumerate() {
        rule.check(i, errors);
    }
}

/// The rules of a template that need neither the charter nor its version,
/// which the driver's read runs too: a template that breaks one
/// costs its version alone there. Every container's environment follows
/// [`check_env`], the CPU limit is above zero, and the memory limit is at
/// least [`MEMORY_BYTES_MIN`]. The strict read checks the
/// limits against the version, which holds them so.
fn check_own_rules(t: &ActorTemplate, at: &str, errors: &mut Errors) {
    for (n, c) in t.containers.iter().enumerate() {
        check_env(&c.env, &format!("{at}.containers[{n}].env"), errors);
    }
    let limits = &t.resources.limits;
    if limits.cpu_millicores == 0 {
        errors.push(
            format!("{at}.resources.limits.cpuMillicores"),
            "is 0: a session needs some CPU",
        );
    }
    if limits.memory_bytes == 0 {
        errors.push(
            format!("{at}.resources.limits.memoryBytes"),
            "is 0: a session needs some memory",
        );
    } else if limits.memory_bytes < MEMORY_BYTES_MIN {
        errors.push(
            format!("{at}.resources.limits.memoryBytes"),
            format!(
                "is {} bytes, and an agent's memory limit is at least 1 MiB ({MEMORY_BYTES_MIN} bytes)",
                limits.memory_bytes
            ),
        );
    }
}

/// A template's name, and the name inside it, against the one worked out from
/// its content.
fn check_names(agent: &Name, i: usize, t: &VersionTemplate, errors: &mut Errors) {
    let at = |field: &str| format!("templates[{i}].{field}");
    let expected = t.template.name_for(agent);
    if t.name != expected {
        errors.push(
            at("name"),
            format!("is {} and the template's content gives {expected}", t.name),
        );
    }
    if t.template.metadata.name != expected {
        errors.push(
            at("template.metadata.name"),
            format!(
                "is {:?} and the template's content gives {expected}",
                t.template.metadata.name
            ),
        );
    }
}

impl Validate for AgentFile {
    fn validate(&self) -> Vec<FieldError> {
        let mut errors = Errors::default();
        check_outside(&self.agent, &self.settings, &self.egress, &mut errors);

        let mut seen: Vec<&Name> = Vec::new();
        for (i, t) in self.templates.iter().enumerate() {
            let at = |field: &str| format!("templates[{i}].{field}");
            if seen.contains(&&t.version) {
                errors.push(
                    at("version"),
                    format!("{} has more than one template", t.version),
                );
            }
            seen.push(&t.version);
            match self.settings.version(&t.version) {
                None => errors.push(
                    at("version"),
                    format!("{} is not one of the versions", t.version),
                ),
                Some(version) => check_template(self, i, t, version, &mut errors),
            }
        }
        for (i, v) in self.settings.versions.iter().enumerate() {
            if self.template_of(&v.name).is_none() {
                errors.push(
                    format!("settings.versions[{i}]"),
                    format!("{} has no template", v.name),
                );
            }
        }
        errors.into_vec()
    }
}

/// A template's environment, which this read can judge without the charter.
///
/// The rule: the variables are sorted by name, so that two renders of one
/// content have one name, and none is listed twice. `PORT` is there and is
/// [`AGENT_PORT`], and `SSL_CERT_FILE` is there and names the trust bundle's
/// file. Beside them there may be one variable more, the
/// one that the charter's credential names for the workload's model: this read
/// cannot see the charter, so it takes any name of the shape of an
/// environment variable (a letter or `_`, then letters, digits and `_`), but
/// its value must be the placeholder that a task's render gives the same
/// variable, and never a real value. Anything else is refused.
fn check_env(env: &[EnvVar], at: &str, errors: &mut Errors) {
    if !env.windows(2).all(|w| w[0].name < w[1].name) {
        errors.push(
            at,
            "list the variables sorted by name, each once, so that a content has one name",
        );
    }
    let port = AGENT_PORT.to_string();
    let bundle = cert_file();
    for (need, value, why) in [
        (
            ENV_PORT,
            port.as_str(),
            "the port the router and the wakeup probe reach the agent on",
        ),
        (ENV_CERT_FILE, bundle.as_str(), "Substrate's trust bundle"),
    ] {
        match env.iter().position(|v| v.name == need) {
            None => errors.push(at, format!("set {need}")),
            Some(i) if env[i].value != value => errors.push(
                format!("{at}[{i}].value"),
                format!("{need} is {value:?}, {why}, and not {:?}", env[i].value),
            ),
            Some(_) => {}
        }
    }
    let others: Vec<(usize, &EnvVar)> = env
        .iter()
        .enumerate()
        .filter(|(_, v)| v.name != ENV_PORT && v.name != ENV_CERT_FILE)
        .collect();
    if others.len() > 1 {
        errors.push(
            at,
            format!(
                "besides {ENV_PORT} and {ENV_CERT_FILE}, a template has at most one variable: the model credential's"
            ),
        );
    }
    for (i, v) in others {
        let shape = v
            .name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && v.name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !shape {
            errors.push(
                format!("{at}[{i}].name"),
                format!(
                    "{:?} is not the name of an environment variable: only {ENV_PORT}, {ENV_CERT_FILE} and a credential's variable are set",
                    v.name
                ),
            );
        }
        if v.value != CREDENTIAL_PLACEHOLDER {
            errors.push(
                format!("{at}[{i}].value"),
                format!(
                    "a credential's variable holds {CREDENTIAL_PLACEHOLDER:?} and never the key"
                ),
            );
        }
    }
}

fn check_template(
    file: &AgentFile,
    i: usize,
    t: &VersionTemplate,
    version: &SessionVersion,
    errors: &mut Errors,
) {
    let at = |field: &str| format!("templates[{i}].{field}");
    let template = &t.template;
    check_names(&file.agent, i, t, errors);
    errors.extend(template.bound_errors(&at("template")));
    let limits = &template.resources.limits;
    match cpu_millicores(&version.cpu) {
        Err(why) => errors.push(at("template.resources.limits.cpuMillicores"), why),
        Ok(want) if limits.cpu_millicores != want => errors.push(
            at("template.resources.limits.cpuMillicores"),
            format!(
                "is {} and version {} has cpu {}",
                limits.cpu_millicores,
                version.name,
                version.cpu.as_str()
            ),
        ),
        Ok(_) => {}
    }
    match memory_bytes(&version.memory) {
        Err(why) => errors.push(at("template.resources.limits.memoryBytes"), why),
        Ok(want) if limits.memory_bytes != want => errors.push(
            at("template.resources.limits.memoryBytes"),
            format!(
                "is {} and version {} has memory {}",
                limits.memory_bytes,
                version.name,
                version.memory.as_str()
            ),
        ),
        Ok(_) => {}
    }
    if template.metadata.atespace.is_empty() {
        errors.push(at("template.metadata.atespace"), "name the atespace");
    }

    let [container] = template.containers.as_slice() else {
        errors.push(
            at("template.containers"),
            "a template has exactly one container",
        );
        return;
    };
    if container.name != CONTAINER {
        errors.push(
            at("template.containers[0].name"),
            format!("the container is named {CONTAINER}"),
        );
    }
    check_env(&container.env, &at("template.containers[0].env"), errors);
    if let Some(ready) = &version.ready
        && container.wakeup_probe.http_get.path != ready.as_str()
    {
        errors.push(
            at("template.containers[0].wakeupProbe.httpGet.path"),
            format!(
                "is {:?} and version {} is ready at {}",
                container.wakeup_probe.http_get.path,
                version.name,
                ready.as_str()
            ),
        );
    }
    if container.image != version.image.as_str() {
        errors.push(
            at("template.containers[0].image"),
            format!("is not the image of version {}", version.name),
        );
    }

    // The volumes: the durable directories as keep-0, keep-1 and so on, then
    // the trust bundle.
    let paths = template.durable_paths();
    let durable = template
        .volumes
        .iter()
        .filter(|v| v.durable_dir.is_some())
        .count();
    let mut names_ok = template.volumes.len() == durable + 1;
    for (n, v) in template.volumes.iter().enumerate() {
        let want = if n < durable {
            format!("keep-{n}")
        } else {
            TRUST_VOLUME.to_owned()
        };
        names_ok &= v.name == want && v.durable_dir.is_some() == (n < durable);
        if v.durable_dir.is_some() == v.system_info.is_some() {
            errors.push(
                format!("templates[{i}].template.volumes[{n}]"),
                "a volume is a durable directory or system info, one of the two",
            );
        }
    }
    if !names_ok {
        errors.push(
            at("template.volumes"),
            format!(
                "hold the durable directories as keep-0, keep-1 and so on, then {TRUST_VOLUME}"
            ),
        );
    }
    if durable == 0 {
        errors.push(
            at("template.volumes"),
            format!(
                "hold at least one durable directory: an agent that keeps no files has {SESSION_DIR}"
            ),
        );
    }
    if paths.len() != durable {
        errors.push(
            at("template.containers[0].volumeMounts"),
            "mount every durable directory, once",
        );
    }
    if !paths.windows(2).all(|w| w[0] < w[1]) {
        errors.push(
            at("template.containers[0].volumeMounts"),
            "the durable directories are in the order of their paths, so that two versions that keep the same ones have the same volumes",
        );
    }
    let mut kept: Vec<&str> = version.files.iter().map(|f| f.as_str()).collect();
    kept.sort_unstable();
    if kept.is_empty() {
        kept.push(SESSION_DIR);
    }
    if paths != kept {
        errors.push(
            at("template.containers[0].volumeMounts"),
            format!("keep {paths:?} and version {} keeps {kept:?}", version.name),
        );
    }
    let trust_mounted = container
        .volume_mounts
        .iter()
        .any(|m| m.name == TRUST_VOLUME && m.mount_path == TRUST_DIR);
    if !trust_mounted || container.volume_mounts.len() != paths.len() + 1 {
        errors.push(
            at("template.containers[0].volumeMounts"),
            format!("mount the trust bundle at {TRUST_DIR}, and nothing but it and the durable directories"),
        );
    }
}
