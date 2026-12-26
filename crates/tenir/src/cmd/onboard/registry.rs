// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The registry the person names, where Tenir pushes the images it builds:
//! the teams' wrapped images and the sample's. Tenir creates no registry
//! and judges none by its kind. The probe pulls as anyone, to say what this
//! machine sees; the cluster reaches the registry with the person's own
//! Secrets, which preflight checks are there.

use std::time::Duration;

use serde::Serialize;
use tenir_oci::registry::{Access, CredentialSource, Probe as OciProbe, ProbeReport};

use super::finding::{Finding, Probe};

const LIMIT: Duration = Duration::from_secs(20);

pub struct Inputs<'a> {
    /// The registry path the person named, such as
    /// `registry.example.com/acme/agents`.
    pub named: Option<&'a str>,
    /// The cluster is for models: nothing is pushed for one, and nothing read
    /// but through a mirror, which the person names with its registry.
    pub models: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Observed {
    /// The registry path Tenir pushes wrapped images to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// What a pull as anyone answered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub probe: Option<ProbeReport>,
}

pub async fn probe(inputs: &Inputs<'_>) -> (Vec<Finding>, Observed) {
    let Some(named) = inputs.named else {
        let finding = if inputs.models {
            Finding::found(
                "registry.named",
                Probe::Registry,
                "No registry is named, and models need none. To pull images from a mirror, name it with --mirror, and its registry with --registry.",
            )
        } else {
            unnamed()
        };
        return (vec![finding], Observed::default());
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
        "No registry is named: Tenir creates none. It pushes the images it builds, the teams' wrapped images and the sample's, to the registry you name, with a Secret you make.",
        "name it with --registry, such as --registry registry.example.com/acme/agents",
    )
}

/// The registry is the person's choice: found once it is named, with what
/// this machine saw of it. Only the Secrets, which preflight reads, can
/// leave it not met.
fn named_finding(named: &str, report: &Result<ProbeReport, String>) -> Finding {
    let id = "registry.named";
    let seen = match report {
        Err(why) => format!("It did not answer from here ({why}), which says nothing of the cluster."),
        Ok(report) => match &report.anonymous_pull {
            Access::Allowed { .. } | Access::Missing => {
                "Anyone may pull from it.".to_owned()
            }
            Access::Denied { .. } => {
                "It asks for a sign-in to pull: the keeper and the wrap Jobs sign in with your Secrets.".to_owned()
            }
            Access::Unreachable { reason } | Access::Failed { reason } => format!(
                "It did not answer from here ({reason}), which says nothing of the cluster."
            ),
        },
    };
    Finding::found(
        id,
        Probe::Registry,
        format!("Tenir pushes the images it builds to {named}. {seen}"),
    )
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

    /// A registry anyone reads, read with GETs alone.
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
            models: false,
        })
        .await;
        assert_eq!(findings[0].status, Status::Found, "{findings:?}");
        assert!(
            findings[0].what.contains("Anyone may pull"),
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

    /// A registry that asks for a sign-in, or does not answer from here,
    /// is still the person's choice: found, never refused for its kind.
    #[tokio::test]
    async fn found_when_it_asks_for_a_sign_in_or_does_not_answer() {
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
            models: false,
        })
        .await;
        assert_eq!(findings[0].status, Status::Found, "{findings:?}");
        assert!(
            findings[0].what.contains("asks for a sign-in"),
            "{findings:?}"
        );
        let finding = named_finding("registry.example.com/acme", &Err("refused".into()));
        assert_eq!(finding.status, Status::Found);
        assert!(
            finding.what.contains("says nothing of the cluster"),
            "{finding:?}"
        );
    }
}
