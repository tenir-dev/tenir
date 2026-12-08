// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The agent's file: `agent.yaml` in the agent's ConfigMap (design section
//! 19.1). `tenir-packs` renders it and the team's session driver reads it, so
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
//! A reader ignores a field it does not know, at the top of the file and in
//! `settings`, so a driver one release behind the renderer still reads the
//! file while a release rolls. A template and an egress rule are strict: the
//! driver must create exactly what was rendered.

use serde::{Deserialize, Serialize};

use super::SessionSettings;
use super::egress::EgressRule;
use super::template::{ActorTemplate, CONTAINER, SESSION_DIR, TRUST_DIR, TRUST_VOLUME};
use crate::name::Name;
use crate::parse::{Errors, FieldError, Validate};

/// The longest an agent's name may be here, so that an actor's name,
/// `<agent>--<12 hex>`, fits in the 63 characters of a Kubernetes name.
pub const ACTOR_AGENT_NAME_MAX: usize = Name::MAX - 2 - 12;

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
    /// The template of `version`, if the file holds one.
    pub fn template_of(&self, version: &Name) -> Option<&VersionTemplate> {
        self.templates.iter().find(|t| &t.version == version)
    }
}

impl Validate for AgentFile {
    fn validate(&self) -> Vec<FieldError> {
        let mut errors = Errors::default();
        for e in self.settings.validate() {
            errors.push(format!("settings.{}", e.field), e.message);
        }
        if self.agent.as_str().contains("--") || self.agent.as_str().len() > ACTOR_AGENT_NAME_MAX {
            errors.push(
                "agent",
                format!(
                    "an agent's name has no '--' and at most {ACTOR_AGENT_NAME_MAX} characters, so that its sessions' actors have names"
                ),
            );
        }
        for (i, rule) in self.egress.iter().enumerate() {
            rule.check(i, &mut errors);
        }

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

fn check_template(
    file: &AgentFile,
    i: usize,
    t: &VersionTemplate,
    version: &super::SessionVersion,
    errors: &mut Errors,
) {
    let at = |field: &str| format!("templates[{i}].{field}");
    let template = &t.template;
    let expected = template.name_for(&file.agent);
    if t.name != expected {
        errors.push(
            at("name"),
            format!("is {} and the template's content gives {expected}", t.name),
        );
    }
    if template.metadata.name != expected {
        errors.push(
            at("template.metadata.name"),
            format!(
                "is {:?} and the template's content gives {expected}",
                template.metadata.name
            ),
        );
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
