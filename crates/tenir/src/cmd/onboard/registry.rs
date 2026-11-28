// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The registry the cluster pulls from: the kind registry on the cluster's
//! Docker network, or the one the person names, and who can read it. A
//! kind worker pulls without signing in, so the registry must let anyone
//! pull. The probe only pulls.

use std::time::Duration;

use serde::Serialize;
use tenir_oci::registry::{Access, CredentialSource, Probe as OciProbe, ProbeReport};

use super::docker::{self, Container};
use super::finding::{Choice, Finding, Probe};

const LIMIT: Duration = Duration::from_secs(20);

pub struct Inputs<'a> {
    pub cluster: &'a str,
    /// A registry path the person named, such as `ghcr.io/acme/agents`.
    pub named: Option<&'a str>,
    pub docker_context: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Registry {
    pub name: String,
    pub running: bool,
    pub networks: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Observed {
    /// The registries Docker runs, or `None` when it could not list them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub registries: Option<Vec<Registry>>,
    /// The registry path the cluster would pull from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The pull's answers: anyone's, and the person's when named.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub probe: Option<ProbeReport>,
}

pub async fn probe(inputs: &Inputs<'_>) -> (Vec<Finding>, Observed) {
    if let Some(named) = inputs.named {
        let report = pull(named, CredentialSource::DockerConfig).await;
        return (
            vec![named_finding(named, &report)],
            Observed {
                path: Some(named.to_owned()),
                probe: report.ok(),
                ..Observed::default()
            },
        );
    }
    let containers = docker::containers(inputs.docker_context).await;
    let (finding, mut observed, to_read) = judge(inputs.cluster, containers);
    let Some(path) = to_read else {
        return (vec![finding], observed);
    };
    let report = pull(&path, CredentialSource::None).await;
    let finding = kind_finding(finding, &path, &report);
    observed.path = Some(path);
    observed.probe = report.ok();
    (vec![finding], observed)
}

/// A pull of the probe image, as anyone, and as the person when asked.
async fn pull(path: &str, credentials: CredentialSource) -> Result<ProbeReport, String> {
    let probe = OciProbe {
        repository: path.to_owned(),
        image: None,
        push: false,
        credentials,
    };
    match tokio::time::timeout(LIMIT, tenir_oci::probe(&probe)).await {
        Err(_) => Err(format!("it did not answer within {} s", LIMIT.as_secs())),
        Ok(Err(e)) => Err(e.to_string()),
        Ok(Ok(report)) => Ok(report),
    }
}

fn registries(containers: &[Container]) -> Vec<Registry> {
    containers
        .iter()
        .filter(|c| c.is_registry())
        .map(|c| Registry {
            name: c.name.clone(),
            running: c.running,
            networks: c.networks.clone(),
            port: c.local_port(),
        })
        .collect()
}

/// The kind registry's finding before it is read, what was seen, and the
/// path to read when there is one.
pub fn judge(
    cluster: &str,
    containers: Result<Vec<Container>, String>,
) -> (Finding, Observed, Option<String>) {
    let id = "registry.kind";
    let containers = match containers {
        Ok(containers) => containers,
        Err(why) => {
            return (
                Finding::unknown(
                    id,
                    Probe::Registry,
                    format!("Registries could not be listed: {why}."),
                ),
                Observed::default(),
                None,
            );
        }
    };
    let found = registries(&containers);
    let observed = Observed {
        registries: Some(found.clone()),
        ..Observed::default()
    };
    let networks: Vec<String> = containers
        .iter()
        .filter(|c| c.kind_cluster.as_deref() == Some(cluster))
        .flat_map(|c| c.networks.clone())
        .collect();
    let describe = |r: &Registry| match (r.port, r.running) {
        (Some(port), true) => format!("{} at localhost:{port}", r.name),
        (_, false) => format!("{}, stopped", r.name),
        (None, true) => format!("{}, with no port on this machine", r.name),
    };
    if networks.is_empty() {
        // No cluster yet: the step that makes it starts a registry of its own.
        let running: Vec<&Registry> = found
            .iter()
            .filter(|r| r.running && r.port.is_some())
            .collect();
        if running.is_empty() {
            return (
                Finding::made_by_a_step(
                    id,
                    Probe::Registry,
                    format!("No registry for {cluster} yet."),
                    "the step kind-cluster starts one with the cluster",
                ),
                observed,
                None,
            );
        }
        let mut options = vec!["a registry of its own".to_owned()];
        options.extend(
            running
                .iter()
                .filter_map(|r| r.port.map(|port| format!("localhost:{port}/{cluster}"))),
        );
        let here: Vec<String> = running.iter().map(|r| describe(r)).collect();
        return (
            Finding::choose(
                id,
                Probe::Registry,
                format!(
                    "No registry for {cluster} yet: the step kind-cluster starts its own, unless you name one. Here already: {}.",
                    here.join("; ")
                ),
                Choice {
                    flag: "--registry",
                    default: "a registry of its own".to_owned(),
                    options,
                },
            ),
            observed,
            None,
        );
    }
    let on_network: Vec<&Registry> = found
        .iter()
        .filter(|r| r.networks.iter().any(|n| networks.contains(n)))
        .collect();
    let network = networks.join(", ");
    if on_network.is_empty() {
        return (
            Finding::made_by_a_step(
                id,
                Probe::Registry,
                format!("The cluster {cluster} has no registry on its network, {network}."),
                "the step kind-cluster starts one on the cluster's network",
            ),
            observed,
            None,
        );
    }
    if let [registry] = on_network.as_slice() {
        return single(cluster, registry, &network, observed, &describe);
    }
    // More than one on the network: `kind-registry` first, as kind's own.
    let mut ordered = on_network.clone();
    ordered.sort_by_key(|r| r.name != "kind-registry");
    let options: Vec<String> = ordered
        .iter()
        .filter_map(|r| r.port.map(|port| format!("localhost:{port}/{cluster}")))
        .collect();
    let names: Vec<String> = ordered.iter().map(|r| describe(r)).collect();
    (
        Finding::choose(
            id,
            Probe::Registry,
            format!(
                "The network {network} has {} registries: {}.",
                ordered.len(),
                names.join("; ")
            ),
            Choice {
                flag: "--registry",
                default: options.first().cloned().unwrap_or_default(),
                options,
            },
        ),
        observed,
        None,
    )
}

fn single(
    cluster: &str,
    registry: &Registry,
    network: &str,
    observed: Observed,
    describe: &dyn Fn(&Registry) -> String,
) -> (Finding, Observed, Option<String>) {
    let id = "registry.kind";
    if !registry.running {
        return (
            Finding::missing(
                id,
                Probe::Registry,
                format!("The registry {} on {network} is stopped.", registry.name),
                format!("docker start {}", registry.name),
            ),
            observed,
            None,
        );
    }
    let Some(port) = registry.port else {
        return (
            Finding::missing(
                id,
                Probe::Registry,
                format!(
                    "The registry {} on {network} publishes no port on this machine, so nothing here can push to it.",
                    registry.name
                ),
                "start it again with -p 127.0.0.1:<port>:5000, as Agent Substrate's kind script does",
            ),
            observed,
            None,
        );
    };
    let what = format!("The registry {} on {network}.", describe(registry));
    (
        Finding::found(id, Probe::Registry, what),
        observed,
        Some(format!("localhost:{port}/{cluster}")),
    )
}

/// The kind registry's finding once read: who can read it.
fn kind_finding(before: Finding, path: &str, report: &Result<ProbeReport, String>) -> Finding {
    let id = "registry.kind";
    match report {
        Err(why) => Finding::unknown(
            id,
            Probe::Registry,
            format!("{} It could not be read: {why}.", before.what),
        ),
        Ok(report) => match &report.anonymous_pull {
            Access::Allowed { .. } | Access::Missing => Finding::found(
                id,
                Probe::Registry,
                format!(
                    "{} Anyone on this machine pulls from {path} without signing in, as the cluster's nodes do.",
                    before.what
                ),
            ),
            Access::Denied { reason } => Finding::missing(
                id,
                Probe::Registry,
                format!(
                    "{} It refuses a pull without signing in, and kind's workers pull without one: {reason}",
                    before.what
                ),
                "run the registry without authentication, as Agent Substrate's kind script does",
            ),
            Access::Unreachable { reason } | Access::Failed { reason } => Finding::missing(
                id,
                Probe::Registry,
                format!("{} It does not answer at {path}: {reason}", before.what),
                "restart it: docker restart <its name>",
            ),
        },
    }
}

fn named_finding(named: &str, report: &Result<ProbeReport, String>) -> Finding {
    let id = "registry.named";
    let report = match report {
        Err(why) => {
            return Finding::unknown(
                id,
                Probe::Registry,
                format!("{named} could not be read: {why}."),
            );
        }
        Ok(report) => report,
    };
    match &report.anonymous_pull {
        Access::Allowed { .. } | Access::Missing => Finding::found(
            id,
            Probe::Registry,
            format!("Anyone may pull from {named}, as kind's workers do."),
        ),
        Access::Denied { reason } => Finding::missing(
            id,
            Probe::Registry,
            format!(
                "{named} needs a sign-in to pull, and kind's workers pull without one: {reason}"
            ),
            "make its packages public, or leave out --registry so that onboarding uses a registry on this machine",
        ),
        Access::Unreachable { reason } | Access::Failed { reason } => Finding::missing(
            id,
            Probe::Registry,
            format!("{named} does not answer: {reason}"),
            "check its name, or leave out --registry so that onboarding uses a registry on this machine",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::onboard::finding::{FixBy, Status};
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn container(
        name: &str,
        image: &str,
        running: bool,
        network: &str,
        port: Option<u16>,
        kind: Option<&str>,
    ) -> Container {
        Container {
            name: name.into(),
            image: image.into(),
            running,
            networks: vec![network.into()],
            ports: port
                .map(|p| ("127.0.0.1".to_owned(), p, 5000))
                .into_iter()
                .collect(),
            kind_cluster: kind.map(str::to_owned),
            onboard_cluster: None,
        }
    }

    fn node(cluster: &str, network: &str) -> Container {
        container(
            &format!("{cluster}-control-plane"),
            "kindest/node:v1.37.0",
            true,
            network,
            None,
            Some(cluster),
        )
    }

    #[test]
    fn missing_made_by_a_step_on_an_empty_machine() {
        let (finding, observed, read) = judge("tenir", Ok(vec![]));
        assert_eq!(finding.status, Status::Missing);
        assert_eq!(finding.fix_by, Some(FixBy::Onboard));
        assert!(read.is_none());
        assert_eq!(observed.registries, Some(vec![]));
    }

    #[test]
    fn choose_when_registries_are_here_and_the_cluster_is_not() {
        let (finding, _, _) = judge(
            "tenir",
            Ok(vec![container(
                "kind-registry",
                "registry:2",
                true,
                "kind",
                Some(5001),
                None,
            )]),
        );
        assert_eq!(finding.status, Status::Choose);
        let choice = finding.choice.expect("choice");
        assert_eq!(choice.flag, "--registry");
        assert_eq!(
            choice.options,
            ["a registry of its own", "localhost:5001/tenir"]
        );
    }

    #[test]
    fn a_stopped_registry_on_the_cluster_s_network_is_missing() {
        let (finding, _, read) = judge(
            "tenir",
            Ok(vec![
                node("tenir", "kind"),
                container(
                    "kind-registry",
                    "registry:3",
                    false,
                    "kind",
                    Some(5001),
                    None,
                ),
            ]),
        );
        assert_eq!(finding.status, Status::Missing);
        assert!(finding.blocks());
        assert_eq!(finding.fix.as_deref(), Some("docker start kind-registry"));
        assert!(read.is_none());
    }

    #[test]
    fn two_registries_on_the_network_are_a_choice() {
        let (finding, _, _) = judge(
            "tenir",
            Ok(vec![
                node("tenir", "kind"),
                container(
                    "other-registry",
                    "registry:3",
                    true,
                    "kind",
                    Some(5002),
                    None,
                ),
                container(
                    "kind-registry",
                    "registry:3",
                    true,
                    "kind",
                    Some(5001),
                    None,
                ),
            ]),
        );
        assert_eq!(finding.status, Status::Choose);
        assert_eq!(
            finding.choice.expect("choice").default,
            "localhost:5001/tenir"
        );
    }

    /// The registry on the cluster's network, read as anyone: found.
    #[tokio::test]
    async fn found_when_anyone_reads_it() {
        let registry = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
                "errors": [{ "code": "MANIFEST_UNKNOWN", "message": "manifest unknown" }],
            })))
            .mount(&registry)
            .await;
        let port = registry.address().port();
        let (before, _, read) = judge(
            "tenir",
            Ok(vec![
                node("tenir", "kind"),
                container(
                    "kind-registry",
                    "registry:3",
                    true,
                    "kind",
                    Some(port),
                    None,
                ),
            ]),
        );
        let path = read.expect("a path to read");
        assert_eq!(path, format!("localhost:{port}/tenir"));
        let report = pull(&path, CredentialSource::None).await;
        let finding = kind_finding(before, &path, &report);
        assert_eq!(finding.status, Status::Found, "{finding:?}");
        assert!(
            finding.what.contains("without signing in"),
            "{}",
            finding.what
        );
        for request in registry.received_requests().await.expect("recorded") {
            assert!(
                matches!(request.method.as_str(), "GET" | "HEAD"),
                "{} {}",
                request.method,
                request.url
            );
        }
    }
}
