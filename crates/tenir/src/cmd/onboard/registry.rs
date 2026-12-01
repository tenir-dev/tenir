// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The registry the person names: the cluster pulls from it, onboarding
//! pushes to it, and the gate reads the images it checks from it, on
//! GitHub's runners. Tenir creates no registry. The probe only pulls, as
//! anyone, and reads no credential of the person's.

use std::time::Duration;

use serde::Serialize;
use tenir_oci::registry::{Access, CredentialSource, Probe as OciProbe, ProbeReport};

use super::finding::{Finding, Probe};

const LIMIT: Duration = Duration::from_secs(20);

pub struct Inputs<'a> {
    /// The registry path the person named, such as `ghcr.io/acme/agents`.
    pub named: Option<&'a str>,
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
    let report = pull(named).await;
    (
        vec![named_finding(named, &report)],
        Observed {
            path: Some(named.to_owned()),
            probe: report.ok(),
        },
    )
}

/// A pull of the probe image, as anyone.
async fn pull(path: &str) -> Result<ProbeReport, String> {
    let probe = OciProbe {
        repository: path.to_owned(),
        image: None,
        push: false,
        credentials: CredentialSource::None,
    };
    match tokio::time::timeout(LIMIT, tenir_oci::probe(&probe)).await {
        Err(_) => Err(format!("it did not answer within {} s", LIMIT.as_secs())),
        Ok(Err(e)) => Err(e.to_string()),
        Ok(Ok(report)) => Ok(report),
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
                "{named} needs a sign-in to pull, and this release pulls without one, on the cluster's nodes and on GitHub's runners: {reason}"
            ),
            "make it readable by anyone, or name another with --registry",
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

    /// A registry anyone reads: found, read with GETs alone.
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
        let (findings, observed) = probe(&Inputs { named: Some(&path) }).await;
        assert_eq!(findings[0].status, Status::Found, "{findings:?}");
        assert!(
            findings[0].what.contains("without signing in"),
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
        let (findings, _) = probe(&Inputs { named: Some(&path) }).await;
        assert_eq!(findings[0].status, Status::Missing, "{findings:?}");
        assert!(findings[0].what.contains("needs a sign-in"), "{findings:?}");
    }
}
