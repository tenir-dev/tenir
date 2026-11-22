// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The registry probe against a real registry: `TENIR_TEST_REGISTRY` names one,
//! such as `localhost:5000`. CI runs a `registry:3` container for it. They
//! are ignored unless asked for: ci.yml and `suite/live.sh` run them with a
//! registry, and without one they fail.

use std::time::{SystemTime, UNIX_EPOCH};

use tenir_oci::registry::{Access, CredentialSource, Credentials, Probe, probe};

/// The registry these tests push to. They are ignored unless it is named.
fn registry() -> String {
    std::env::var("TENIR_TEST_REGISTRY")
        .ok()
        .filter(|r| !r.is_empty())
        .expect("TENIR_TEST_REGISTRY names the registry these tests push to")
}

fn unique() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    format!("run-{nanos}")
}

#[ignore = "needs a registry at TENIR_TEST_REGISTRY: ci.yml and suite/live.sh run it"]
#[tokio::test]
async fn pushes_and_pulls_the_probe_image() {
    let registry = registry();
    let repository = format!("{registry}/tenir-test/{}", unique());
    let report = probe(&Probe {
        repository: repository.clone(),
        image: None,
        push: true,
        credentials: CredentialSource::None,
    })
    .await
    .expect("probe");

    assert_eq!(report.credentials, Credentials::None);
    let Some(Access::Allowed { digest: pushed }) = &report.push else {
        panic!("push: {:?}", report.push);
    };
    assert!(pushed.starts_with("sha256:"), "{pushed}");
    assert_eq!(
        report.anonymous_pull,
        Access::Allowed {
            digest: pushed.clone()
        }
    );
    assert!(report.anonymous_pull_allowed());
    assert_eq!(report.image, format!("{repository}/tenir-probe:probe"));
}

#[ignore = "needs a registry at TENIR_TEST_REGISTRY: ci.yml and suite/live.sh run it"]
#[tokio::test]
async fn a_missing_image_is_missing() {
    let registry = registry();
    let repository = format!("{registry}/tenir-test/{}", unique());
    let report = probe(&Probe {
        image: Some(format!("{repository}/nothing:here")),
        repository,
        push: false,
        credentials: CredentialSource::None,
    })
    .await
    .expect("probe");

    assert_eq!(report.anonymous_pull, Access::Missing);
    assert!(report.push.is_none(), "nothing is pushed unless asked");
}

#[ignore = "needs a registry at TENIR_TEST_REGISTRY: ci.yml and suite/live.sh run it"]
#[tokio::test]
async fn a_closed_port_is_unreachable() {
    registry();
    let report = probe(&Probe {
        repository: "localhost:1/agents".to_owned(),
        image: None,
        push: false,
        credentials: CredentialSource::None,
    })
    .await
    .expect("probe");

    assert!(
        matches!(report.anonymous_pull, Access::Unreachable { .. }),
        "{:?}",
        report.anonymous_pull
    );
}
