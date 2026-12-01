// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The installer's settings: one `SubstrateInstall` document, as `ate-setup`
//! from Agent Substrate v1.0.0 reads it with `--config`.
//!
//! The installer's own rules (`docs/reference/upstream.md`, The installer's
//! settings): a setting
//! that holds a list is one comma-separated string, a setting that holds JSON
//! is a quoted string, and nested maps are dotted keys. Tenir's rules on top:
//! gVisor only, the bootstrap owners named and never the shared `ate-client`,
//! whose token anyone with a little access can mint, and the router's
//! allowed identities given.

use std::collections::BTreeMap;
use std::fmt;

use serde_json::{Map, Value};

pub const API_VERSION: &str = "install.ate.dev/v1alpha1";
pub const KIND: &str = "SubstrateInstall";

/// Settings that hold JSON, which the installer reads only as quoted strings.
const JSON_SETTINGS: &[&str] = &["atenet.egress.credentialProvider"];

/// A settings document, by dotted key.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    values: BTreeMap<String, Value>,
}

/// One setting that differs between two documents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Difference {
    pub key: String,
    pub found: Option<String>,
    pub wanted: Option<String>,
}

impl fmt::Display for Difference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let show = |v: &Option<String>| v.clone().unwrap_or_else(|| "(not set)".into());
        write!(
            f,
            "{}: {} instead of {}",
            self.key,
            show(&self.found),
            show(&self.wanted)
        )
    }
}

impl Settings {
    /// Reads a document. Refuses what the installer refuses: a list, a JSON
    /// setting that is not a string, or another kind of document.
    pub fn parse(text: &str) -> Result<Self, String> {
        let document: Value = serde_saphyr::from_str(text).map_err(|e| e.to_string())?;
        let Value::Object(document) = document else {
            return Err("the settings are not a map".into());
        };
        let mut values = BTreeMap::new();
        flatten("", &document, &mut values)?;
        if values.get("apiVersion").and_then(Value::as_str) != Some(API_VERSION)
            || values.get("kind").and_then(Value::as_str) != Some(KIND)
        {
            return Err(format!("the settings are not a {API_VERSION} {KIND}"));
        }
        for key in JSON_SETTINGS {
            if let Some(value) = values.get(*key) {
                let Some(text) = value.as_str() else {
                    return Err(format!("{key} holds JSON, which must be a quoted string"));
                };
                serde_json::from_str::<Value>(text)
                    .map_err(|e| format!("{key} is not JSON: {e}"))?;
            }
        }
        Ok(Self { values })
    }

    /// A setting's value as text, or `None` when it is not set.
    pub fn get(&self, key: &str) -> Option<String> {
        self.values.get(key).map(text)
    }

    /// A list setting's items.
    pub fn list(&self, key: &str) -> Vec<String> {
        self.get(key)
            .map(|v| {
                v.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// What breaks Tenir's rules, one line each.
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if self.get("sandboxClasses").as_deref() != Some("gvisor") {
            problems.push("sandboxClasses: Tenir runs gVisor only".to_owned());
        }
        for key in ["images.repo", "images.tag"] {
            if self.get(key).is_none() {
                problems.push(format!("{key}: is not set"));
            }
        }
        let namespace = self.get("namespace").unwrap_or_else(|| "ate-system".into());
        let owners = self.list("ateapi.authz.bootstrapOwners");
        if owners.is_empty() {
            problems.push(
                "ateapi.authz.bootstrapOwners: is not set, so the installer would add ate-client"
                    .to_owned(),
            );
        }
        let shared = format!("system:serviceaccount:{namespace}:ate-client");
        if owners.contains(&shared) {
            problems.push(format!(
                "ateapi.authz.bootstrapOwners: {shared} makes anyone who can mint its token a global owner"
            ));
        }
        let identities = self.list("ingressAllowedSPIFFEIDs");
        if identities.is_empty() {
            problems.push("ingressAllowedSPIFFEIDs: is not set".to_owned());
        }
        for identity in identities {
            if !identity.starts_with("spiffe://") {
                problems.push(format!(
                    "ingressAllowedSPIFFEIDs: {identity} is not a SPIFFE ID"
                ));
            }
        }
        problems
    }

    /// The settings where `self` differs from `wanted`.
    pub fn differences(&self, wanted: &Settings) -> Vec<Difference> {
        let mut keys: Vec<&String> = self.values.keys().chain(wanted.values.keys()).collect();
        keys.sort();
        keys.dedup();
        keys.into_iter()
            .filter_map(|key| {
                let (found, wanted) = (self.get(key), wanted.get(key));
                (found != wanted).then(|| Difference {
                    key: key.clone(),
                    found,
                    wanted,
                })
            })
            .collect()
    }
}

fn flatten(
    prefix: &str,
    map: &Map<String, Value>,
    out: &mut BTreeMap<String, Value>,
) -> Result<(), String> {
    for (key, value) in map {
        let key = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        match value {
            Value::Object(inner) if !JSON_SETTINGS.contains(&key.as_str()) => {
                flatten(&key, inner, out)?;
            }
            Value::Array(_) => {
                return Err(format!(
                    "{key} is a list; the installer takes a list as one comma-separated string"
                ));
            }
            _ => {
                out.insert(key, value.clone());
            }
        }
    }
    Ok(())
}

fn text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"apiVersion: install.ate.dev/v1alpha1
kind: SubstrateInstall
images: { repo: ghcr.io/agent-substrate/substrate, tag: v1.0.0 }
sandboxClasses: gvisor
atenet: { egress: { credentialProvider: '{"name":"k8s.io"}' } }
ateapi: { authz: { bootstrapOwners: "system:serviceaccount:tenir-install:agent-substrate-installer" } }
ingressAllowedSPIFFEIDs: spiffe://cluster.local/ns/ax-system/sa/ax-server,spiffe://cluster.local/ns/tenir-system/sa/tenir-keeper
storage: { bucketName: acme-ate-snapshots, snapshotLocation: "s3://acme-ate-snapshots/" }
"#;

    #[test]
    fn reads_dotted_keys_and_lists() {
        let settings = Settings::parse(GOOD).expect("valid");
        assert_eq!(
            settings.get("storage.bucketName").as_deref(),
            Some("acme-ate-snapshots")
        );
        assert_eq!(settings.list("ingressAllowedSPIFFEIDs").len(), 2);
        assert_eq!(
            settings.get("atenet.egress.credentialProvider").as_deref(),
            Some(r#"{"name":"k8s.io"}"#)
        );
        assert!(settings.problems().is_empty(), "{:?}", settings.problems());
    }

    #[test]
    fn refuses_what_the_installer_refuses() {
        let list = GOOD.replace(
            "ingressAllowedSPIFFEIDs: spiffe://cluster.local/ns/ax-system/sa/ax-server,spiffe://cluster.local/ns/tenir-system/sa/tenir-keeper",
            "ingressAllowedSPIFFEIDs: [spiffe://a]",
        );
        assert_eq!(
            Settings::parse(&list).unwrap_err(),
            "ingressAllowedSPIFFEIDs is a list; the installer takes a list as one comma-separated string"
        );
        let map = GOOD.replace(r#"'{"name":"k8s.io"}'"#, r#"{ name: k8s.io }"#);
        assert_eq!(
            Settings::parse(&map).unwrap_err(),
            "atenet.egress.credentialProvider holds JSON, which must be a quoted string"
        );
    }

    #[test]
    fn the_shared_client_is_never_an_owner_and_gvisor_is_the_only_sandbox() {
        let text = GOOD
            .replace(
                "system:serviceaccount:tenir-install:agent-substrate-installer",
                "system:serviceaccount:ate-system:ate-client",
            )
            .replace("sandboxClasses: gvisor", "sandboxClasses: gvisor,microvm");
        assert_eq!(
            Settings::parse(&text).unwrap().problems(),
            [
                "sandboxClasses: Tenir runs gVisor only",
                "ateapi.authz.bootstrapOwners: system:serviceaccount:ate-system:ate-client makes anyone who can mint its token a global owner",
            ]
        );
    }

    #[test]
    fn differences_name_each_setting() {
        let found = Settings::parse(&GOOD.replace("tag: v1.0.0", "tag: v1.0.1")).unwrap();
        let wanted = Settings::parse(GOOD).unwrap();
        let differences: Vec<String> = found
            .differences(&wanted)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(differences, ["images.tag: v1.0.1 instead of v1.0.0"]);
    }
}
