// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The check that a wrapped image is its original plus exactly the runner
//! layer: the original's layers with that one appended, the original's
//! config with the layer's uncompressed digest added, and one history entry
//! when the original keeps a history, and the rest of the manifest as it
//! was. It reads manifests and configs, never layers.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::registry::CredentialSource;
use crate::wrap::{self, Endpoint, Image, Layer, WrapError};

/// A wrapped image, and what it was made from.
#[derive(Debug, Clone)]
pub struct Check<'a> {
    pub wrapped: &'a str,
    /// The owner's image.
    pub original: &'a str,
    /// The runner layer's artifact.
    pub runner: &'a str,
    /// The cluster's node architecture. Empty for the wrapped image's own.
    pub architecture: &'a str,
    pub credentials: &'a CredentialSource,
    pub endpoints: &'a [Endpoint],
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckReport {
    /// The wrapped image, pinned by digest.
    pub wrapped: String,
    /// The owner's image, pinned by digest.
    pub original: String,
    /// The runner layer's digest.
    pub layer: String,
    /// How the wrapped image differs from the original plus the runner
    /// layer; empty when it is exactly that.
    pub differences: Vec<String>,
    /// The original's own command, its entrypoint followed by its command,
    /// for the wrapped image's architecture: what a task of it runs.
    #[serde(default)]
    pub command: Vec<String>,
}

impl CheckReport {
    pub fn holds(&self) -> bool {
        self.differences.is_empty()
    }
}

pub async fn check(check: &Check<'_>) -> Result<CheckReport, WrapError> {
    let (_, wrapped) = wrap::open(
        check.wrapped,
        check.architecture,
        check.credentials,
        check.endpoints,
    )
    .await?;
    let architecture = wrapped
        .config
        .get("architecture")
        .and_then(serde_json::Value::as_str)
        .unwrap_or(check.architecture)
        .to_owned();
    let open = |given| wrap::open(given, &architecture, check.credentials, check.endpoints);
    let (_, original) = open(check.original).await?;
    let (_, runner) = open(check.runner).await?;
    let layer = wrap::runner_layer(&runner)?;
    let argv = |field: &str| -> Vec<String> {
        original.config["config"][field]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect()
    };
    let mut command = argv("Entrypoint");
    command.extend(argv("Cmd"));
    Ok(CheckReport {
        differences: differences(&original, &layer, &wrapped),
        wrapped: wrapped.pinned(),
        original: original.pinned(),
        layer: layer.digest,
        command,
    })
}

/// How `wrapped` differs from `original` plus `layer`.
pub(crate) fn differences(original: &Image, layer: &Layer, wrapped: &Image) -> Vec<String> {
    let mut differences = Vec::new();
    let expected: Vec<&str> = original
        .layer_digests()
        .into_iter()
        .chain([layer.digest.as_str()])
        .collect();
    let found = wrapped.layer_digests();
    for (i, digest) in found.iter().enumerate() {
        match expected.get(i) {
            Some(want) if want == digest => {}
            Some(want) => differences.push(format!(
                "layer {} is {digest}, where it should be {want}",
                i + 1
            )),
            None => differences.push(format!(
                "layer {}, {digest}, is one more than the original plus the runner layer",
                i + 1
            )),
        }
    }
    if found.len() < expected.len() {
        differences.push(format!(
            "it has {}, where the original plus the runner layer has {}",
            layers(found.len()),
            layers(expected.len())
        ));
    }

    match wrap::wrapped_config(original, layer) {
        Ok(config) => differ(
            &config,
            &wrapped.config,
            "its config's",
            &[],
            &mut differences,
        ),
        Err(e) => differences.push(format!("the original's config cannot take the layer: {e}")),
    }
    differ(
        &original.manifest,
        &wrapped.manifest,
        "its manifest's",
        &["layers", "config"],
        &mut differences,
    );
    let descriptor = |image: &Image| {
        image
            .manifest
            .pointer("/config/mediaType")
            .cloned()
            .unwrap_or(Value::Null)
    };
    if descriptor(original) != descriptor(wrapped) {
        differences.push("its manifest's config media type differs from the original's".to_owned());
    }
    differences
}

fn layers(n: usize) -> String {
    if n == 1 {
        "1 layer".to_owned()
    } else {
        format!("{n} layers")
    }
}

/// The top-level fields, apart from `skip`, in which `found` differs from `want`.
fn differ(want: &Value, found: &Value, whose: &str, skip: &[&str], out: &mut Vec<String>) {
    let (Some(want), Some(found)) = (want.as_object(), found.as_object()) else {
        if want != found {
            out.push(format!("{whose} document differs"));
        }
        return;
    };
    let keys: BTreeSet<&String> = want.keys().chain(found.keys()).collect();
    for key in keys {
        if skip.contains(&key.as_str()) || want.get(key) == found.get(key) {
            continue;
        }
        out.push(match (want.get(key), found.get(key)) {
            (Some(_), None) => format!("{whose} {key} is missing"),
            (None, Some(_)) => format!("{whose} {key} was added"),
            _ => format!("{whose} {key} differs from what the wrap gives"),
        });
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::wrap::documents;
    use crate::wrap::tests::{image, layer};

    fn wrapped(original: &Image, layer: &Layer) -> Image {
        let documents = documents(original, layer).expect("documents");
        Image {
            given: "registry.test/tenir/agent:wrap".to_owned(),
            name: "registry.test/tenir/agent:wrap".parse().expect("reference"),
            reference: "registry.test/tenir/agent:wrap".parse().expect("reference"),
            digest: documents.manifest_digest.clone(),
            index_digest: None,
            manifest: serde_json::from_slice(&documents.manifest).expect("manifest"),
            config: serde_json::from_slice(&documents.config).expect("config"),
        }
    }

    #[test]
    fn a_wrapped_image_is_the_original_plus_the_layer() {
        for (layers, history, docker) in [
            (&["one"][..], true, false),
            (&["one", "two", "three", "four"][..], false, true),
        ] {
            let original = image(layers, history, docker);
            let wrapped = wrapped(&original, &layer());
            assert_eq!(
                differences(&original, &layer(), &wrapped),
                Vec::<String>::new()
            );
        }
    }

    #[test]
    fn one_more_layer_fails() {
        let original = image(&["one"], true, false);
        let mut wrapped = wrapped(&original, &layer());
        wrapped.manifest["layers"]
            .as_array_mut()
            .expect("layers")
            .push(json!({ "mediaType": "x", "digest": "sha256:extra", "size": 1 }));
        assert_eq!(
            differences(&original, &layer(), &wrapped),
            ["layer 3, sha256:extra, is one more than the original plus the runner layer"]
        );
    }

    #[test]
    fn the_original_alone_fails() {
        let original = image(&["one"], false, false);
        let differences = differences(&original, &layer(), &original);
        assert!(
            differences.contains(
                &"it has 1 layer, where the original plus the runner layer has 2 layers".to_owned()
            ),
            "{differences:?}"
        );
        assert!(
            differences
                .contains(&"its config's rootfs differs from what the wrap gives".to_owned()),
            "{differences:?}"
        );
    }

    #[test]
    fn a_changed_command_fails() {
        let original = image(&["one"], true, false);
        let mut wrapped = wrapped(&original, &layer());
        wrapped.config["config"]["Entrypoint"] = json!(["/bin/sh"]);
        assert_eq!(
            differences(&original, &layer(), &wrapped),
            ["its config's config differs from what the wrap gives"]
        );
    }
}
