// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The registry the person names: the cluster pulls from it, onboarding
//! pushes to it, and the gate reads the images it checks from it, on
//! GitHub's runners. Tenir creates no registry. The probe only pulls: as
//! anyone, and with the read credentials' file the person gave, read as a
//! file alone.

use std::time::Duration;

use serde::Serialize;
use tenir_oci::registry::{Access, CredentialSource, Probe as OciProbe, ProbeReport};

use super::finding::{Finding, Probe};

const LIMIT: Duration = Duration::from_secs(20);

pub struct Inputs<'a> {
    /// The registry path the person named, such as `ghcr.io/acme/agents`.
    pub named: Option<&'a str>,
    /// The file of the registry's read credentials: `--registry-read-auth`,
    /// or else `--registry-auth`.
    pub credentials: Option<&'a std::path::Path>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Observed {
    /// The registry path the cluster pulls from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// What a pull as anyone answered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub probe: Option<ProbeReport>,
}

pub async fn probe(inputs: &Inputs<'_>) -> (Vec<Finding>, Observed) {
    let Some(named) = inputs.named else {
        return (vec![unnamed()], Observed::default());
    };
    let credentials = match inputs.credentials {
        Some(path) => CredentialSource::Registry {
            path: path.to_owned(),
            host: super::credentials::host(named).to_owned(),
        },
        None => CredentialSource::None,
    };
    let report = pull(named, credentials).await;
    (
        vec![beyond_github(named, named_finding(named, &report))],
        Observed {
            path: Some(named.to_owned()),
            probe: report.ok(),
        },
    )
}

/// A pull of the probe image, as anyone, and with the credentials given.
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

/// A registry this machine reaches that GitHub's runners cannot: the
/// cluster may pull from it, but the gate, which reads the images it checks
/// on GitHub's runners, cannot.
fn beyond_github(named: &str, finding: Finding) -> Finding {
    if finding.status != super::finding::Status::Found || !on_this_machine(named) {
        return finding;
    }
    Finding::unknown(
        finding.id,
        Probe::Registry,
        format!(
            "GitHub's runners cannot reach {named}: it is on this machine or its own network. The cluster's nodes may pull from it, but the gate checks the images on GitHub's runners, and needs a registry they reach."
        ),
    )
    .with_fix("for the gate, name a registry that GitHub's runners reach with --registry, such as ghcr.io/acme/agents")
}

/// Whether the registry's host is this machine, or a name or address of a
/// network of its own: `localhost`, a loopback, private or link-local
/// address, a `.local` or `.internal` name, or one label with a port, as
/// `kind-registry:5000`.
fn on_this_machine(named: &str) -> bool {
    let host = super::credentials::host(named).to_ascii_lowercase();
    let (name, port) = match host.strip_prefix('[') {
        Some(rest) => match rest.split_once(']') {
            Some((name, port)) => (name, !port.is_empty()),
            None => (rest, false),
        },
        None => match host.rsplit_once(':') {
            Some((name, _)) => (name, true),
            None => (host.as_str(), false),
        },
    };
    if name == "localhost"
        || [".localhost", ".local", ".internal"]
            .iter()
            .any(|end| name.ends_with(end))
    {
        return true;
    }
    match name.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => {
            ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.is_unspecified()
        }
        Ok(std::net::IpAddr::V6(ip)) => {
            let first = ip.segments()[0];
            ip.is_loopback()
                || ip.is_unspecified()
                || first & 0xfe00 == 0xfc00
                || first & 0xffc0 == 0xfe80
        }
        // One label is no name on the internet: with a port, it is a
        // registry's host; without, Docker reads it as Docker Hub's path.
        Err(_) => port && !name.contains('.'),
    }
}

fn unnamed() -> Finding {
    Finding::missing(
        "registry.named",
        Probe::Registry,
        "No registry is named: Tenir creates none. The cluster pulls every image it runs from the registry you name, and the gate reads the images it checks there.",
        "name it with --registry, such as --registry ghcr.io/acme/agents",
    )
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
    if let tenir_oci::registry::Credentials::Unusable { reason } = &report.credentials {
        return Finding::missing(
            id,
            Probe::Registry,
            format!("The credentials given for {named} cannot be used: {reason}"),
            "give a file that holds them with --registry-auth or --registry-read-auth",
        );
    }
    match &report.pull {
        Some(Access::Allowed { .. } | Access::Missing) => {
            return Finding::found(
                id,
                Probe::Registry,
                format!(
                    "{named} answers a pull with the read credentials given: the gate on GitHub's runners reads it with them, and the cluster's nodes pull as they are set up to."
                ),
            );
        }
        Some(Access::Denied { reason }) => {
            return Finding::missing(
                id,
                Probe::Registry,
                format!("{named} refused a pull with the read credentials given: {reason}"),
                "give credentials that may pull from it with --registry-read-auth or --registry-auth",
            );
        }
        _ => {}
    }
    match &report.anonymous_pull {
        Access::Allowed { .. } | Access::Missing => Finding::found(
            id,
            Probe::Registry,
            format!(
                "Anyone may pull from {named}: the cluster's nodes and the gate on GitHub's runners read it without signing in."
            ),
        ),
        Access::Denied { reason } => Finding::missing(
            id,
            Probe::Registry,
            format!(
                "{named} needs a sign-in to pull, on the cluster's nodes and on GitHub's runners: {reason}"
            ),
            "give its credentials as a file with --registry-auth, and read-only ones with --registry-read-auth, or make it readable by anyone",
        ),
        Access::Unreachable { reason } | Access::Failed { reason } => Finding::missing(
            id,
            Probe::Registry,
            format!("{named} does not answer: {reason}"),
            "check its name, or name another with --registry",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::onboard::finding::{FixBy, Status};
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn a_registry_not_named_is_missing_and_the_person_s() {
        let finding = unnamed();
        assert_eq!(finding.status, Status::Missing);
        assert_eq!(finding.fix_by, Some(FixBy::Person));
        assert!(finding.blocks());
        assert!(
            finding
                .fix
                .as_deref()
                .is_some_and(|f| f.contains("--registry"))
        );
    }

    #[test]
    fn a_registry_on_this_machine_is_beyond_github_s_runners() {
        for here in [
            "localhost:5021/tenir",
            "127.0.0.1:5000/acme",
            "[::1]:5000/acme",
            "192.168.1.20:5000/acme",
            "10.0.0.4/acme",
            "kind-registry:5000/acme",
            "registry.local/acme",
            "host.docker.internal:5000/acme",
        ] {
            assert!(on_this_machine(here), "{here}");
        }
        for there in [
            "ghcr.io/acme/agents",
            "registry.example.com:5000/acme",
            "203.0.113.7:5000/acme",
            "acme/agents",
        ] {
            assert!(!on_this_machine(there), "{there}");
        }
    }

    #[test]
    fn only_a_registry_found_on_this_machine_is_judged_unknown() {
        let found = || Finding::found("registry.named", Probe::Registry, "found");
        let public = beyond_github("ghcr.io/acme/agents", found());
        assert_eq!(public.status, Status::Found);
        let here = beyond_github("localhost:5021/tenir", found());
        assert_eq!(here.status, Status::Unknown);
        assert!(!here.blocks());
        assert!(
            here.what.contains("GitHub's runners cannot reach"),
            "{}",
            here.what
        );
        assert!(
            here.fix
                .as_deref()
                .is_some_and(|f| f.contains("--registry"))
        );
        let refused = Finding::missing("registry.named", Probe::Registry, "refused", "fix");
        assert_eq!(
            beyond_github("localhost:5021/tenir", refused).status,
            Status::Missing
        );
    }

    /// A registry anyone reads, here on this machine: read with GETs alone,
    /// and said to be beyond GitHub's runners.
    #[tokio::test]
    async fn found_when_anyone_reads_it() {
        let registry = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
                "errors": [{ "code": "MANIFEST_UNKNOWN", "message": "manifest unknown" }],
            })))
            .mount(&registry)
            .await;
        let path = format!("localhost:{}/acme", registry.address().port());
        let (findings, observed) = probe(&Inputs {
            named: Some(&path),
            credentials: None,
        })
        .await;
        assert_eq!(findings[0].status, Status::Unknown, "{findings:?}");
        assert!(
            findings[0].what.contains("GitHub's runners cannot reach"),
            "{}",
            findings[0].what
        );
        assert_eq!(observed.path.as_deref(), Some(path.as_str()));
        for request in registry.received_requests().await.expect("recorded") {
            assert!(
                matches!(request.method.as_str(), "GET" | "HEAD"),
                "{} {}",
                request.method,
                request.url
            );
        }
    }

    /// A registry that asks for a sign-in to pull: missing, with its fix.
    #[tokio::test]
    async fn missing_when_it_asks_for_a_sign_in() {
        let registry = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
                "errors": [{ "code": "UNAUTHORIZED", "message": "authentication required" }],
            })))
            .mount(&registry)
            .await;
        let path = format!("localhost:{}/acme", registry.address().port());
        let (findings, _) = probe(&Inputs {
            named: Some(&path),
            credentials: None,
        })
        .await;
        assert_eq!(findings[0].status, Status::Missing, "{findings:?}");
        assert!(findings[0].what.contains("needs a sign-in"), "{findings:?}");
    }
}
