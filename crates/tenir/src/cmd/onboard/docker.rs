// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The containers Docker runs, as `docker ps -a` lists them: the cluster
//! probe looks for kind's nodes among them, the registry probe for
//! registries.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::exec::{self, Read};

/// The label kind puts on each node of a cluster, with the cluster's name.
const KIND_CLUSTER: &str = "io.x-k8s.kind.cluster";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Container {
    pub name: String,
    pub image: String,
    pub running: bool,
    pub networks: Vec<String>,
    /// The ports published on the host, as (host address, host port, container port).
    pub ports: Vec<(String, u16, u16)>,
    /// The kind cluster it is a node of.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind_cluster: Option<String>,
    /// The cluster onboarding started it for, by its label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub onboard_cluster: Option<String>,
}

impl Container {
    /// A registry's image: `registry:3`, `registry:2`, or the same by digest.
    pub fn is_registry(&self) -> bool {
        let image = self
            .image
            .strip_prefix("docker.io/library/")
            .unwrap_or(&self.image);
        image == "registry" || image.starts_with("registry:") || image.starts_with("registry@")
    }

    /// The port this machine reaches a registry on, published from its 5000.
    pub fn local_port(&self) -> Option<u16> {
        self.ports
            .iter()
            .find(|(host, _, inside)| {
                *inside == 5000
                    && matches!(host.as_str(), "127.0.0.1" | "0.0.0.0" | "" | "localhost")
            })
            .map(|(_, port, _)| *port)
    }
}

/// The containers, or why they could not be listed.
pub async fn containers(context: Option<&str>) -> Result<Vec<Container>, String> {
    let output = exec::run(
        &Read::DockerContainers {
            context: context.map(str::to_owned),
        },
        Duration::from_secs(15),
    )
    .await
    .map_err(|e| e.to_string())?;
    if !output.success {
        return Err(format!(
            "Docker does not answer: {}",
            output.first_error_line()
        ));
    }
    Ok(parse(&output.stdout))
}

/// One container a line, in `docker ps --format '{{json .}}'`'s form.
pub fn parse(stdout: &str) -> Vec<Container> {
    stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line.trim()).ok())
        .map(|c| {
            let text = |key: &str| c[key].as_str().unwrap_or_default().to_owned();
            let labels = text("Labels");
            let label = |name: &str| {
                labels.split(',').find_map(|pair| {
                    pair.split_once('=')
                        .filter(|(key, _)| *key == name)
                        .map(|(_, value)| value.to_owned())
                })
            };
            let kind_cluster = label(KIND_CLUSTER);
            let onboard_cluster = label(super::kind::LABEL);
            Container {
                name: text("Names"),
                image: text("Image"),
                running: text("State") == "running",
                networks: text("Networks")
                    .split(',')
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                    .map(str::to_owned)
                    .collect(),
                ports: ports(&text("Ports")),
                kind_cluster,
                onboard_cluster,
            }
        })
        .collect()
}

/// `127.0.0.1:5001->5000/tcp, [::1]:5001->5000/tcp` as (address, port, port).
fn ports(text: &str) -> Vec<(String, u16, u16)> {
    text.split(',')
        .filter_map(|mapping| {
            let (host, inside) = mapping.trim().split_once("->")?;
            let inside: u16 = inside.split('/').next()?.parse().ok()?;
            let (address, port) = host.rsplit_once(':')?;
            Some((address.to_owned(), port.parse().ok()?, inside))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_kind_s_nodes_and_registries() {
        let stdout = r#"{"Image":"kindest/node:v1.37.0@sha256:1234","Labels":"io.x-k8s.kind.role=control-plane,io.x-k8s.kind.cluster=lab","Names":"lab-control-plane","Networks":"kind","Ports":"127.0.0.1:61234->6443/tcp","State":"running"}
{"Image":"registry:3","Labels":"","Names":"kind-registry","Networks":"bridge,kind","Ports":"127.0.0.1:5001->5000/tcp, [::1]:5001->5000/tcp","State":"exited"}
not json
"#;
        let found = parse(stdout);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].kind_cluster.as_deref(), Some("lab"));
        assert!(found[0].running);
        assert!(!found[0].is_registry());
        assert!(found[1].is_registry());
        assert!(!found[1].running);
        assert_eq!(found[1].networks, ["bridge", "kind"]);
        assert_eq!(found[1].local_port(), Some(5001));
    }
}
