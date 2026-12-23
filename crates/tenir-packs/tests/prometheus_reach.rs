// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The Prometheus that reads the models and their door, Tenir's or the
//! cluster's: what it scrapes lets it in, and no other.

use std::path::Path;

use serde_json::{Value, json};
use tenir_packs::Index;
use tenir_packs::render::{ArgoCd, Generated, render};
use tenir_record::{Name, Snapshot};

/// The platform with models, with Tenir's own Prometheus or without it, and with
/// the cluster's that the charter names or without it.
fn rendered(own: bool, theirs: bool) -> Generated {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/packs/models");
    let (record, _) = Snapshot::from_dir(&dir).unwrap();
    let mut files = record.files.clone();
    let charter = files.get_mut("charter/lab.yaml").unwrap();
    let text = std::str::from_utf8(charter).unwrap().to_owned();
    *charter = text
        .lines()
        .filter(|l| theirs || !l.contains("prometheus:"))
        .map(|l| format!("{l}\n"))
        .collect::<String>()
        .into_bytes();
    let platform = files.get_mut("platform/lab/platform.yaml").unwrap();
    if own {
        let text = std::str::from_utf8(platform).unwrap();
        *platform = text
            .replace("components:\n", "components:\n  - { name: prometheus, pack: prometheus, version: v3.17.0, reason: Models need it. }\n")
            .into_bytes();
    }
    let (record, errors) = Snapshot::from_files(files);
    assert!(errors.is_empty(), "{errors:#?}");
    render(
        &record,
        &Name::new("lab").unwrap(),
        &Index::builtin().unwrap(),
        &ArgoCd,
    )
    .unwrap_or_else(|e| panic!("{e:#?}"))
}

fn all(tree: &Generated) -> Vec<Value> {
    tree.files
        .iter()
        .filter(|(p, _)| p.to_string().ends_with(".yaml"))
        .flat_map(|(_, b)| {
            serde_saphyr::from_multiple::<Value>(std::str::from_utf8(b).unwrap()).unwrap()
        })
        .collect()
}

/// `(namespace, what the policy selects, port)` of each rule that lets in the
/// Prometheus of `namespace`. Beside it, a rule has the keeper at most.
fn admits(objects: &[Value], namespace: &str) -> Vec<(String, String, u64)> {
    let of =
        |namespace: &str| json!({ "matchLabels": { "kubernetes.io/metadata.name": namespace } });
    let prometheus = json!({
        "namespaceSelector": of(namespace),
        "podSelector": { "matchLabels": { "app.kubernetes.io/name": "prometheus" } },
    });
    let keeper = json!({ "namespaceSelector": of("tenir-system") });
    let mut found = Vec::new();
    for o in objects.iter().filter(|o| o["kind"] == "NetworkPolicy") {
        for rule in o["spec"]["ingress"].as_array().into_iter().flatten() {
            let peers = rule["from"].as_array().unwrap();
            if peers.contains(&prometheus) {
                let others: Vec<_> = peers.iter().filter(|p| **p != prometheus).collect();
                assert!(others.iter().all(|p| **p == keeper), "{others:?}");
                for port in rule["ports"].as_array().unwrap() {
                    found.push((
                        o["metadata"]["namespace"].as_str().unwrap().to_owned(),
                        o["spec"]["podSelector"]["matchLabels"]["app.kubernetes.io/name"]
                            .as_str()
                            .unwrap()
                            .to_owned(),
                        port["port"].as_u64().unwrap(),
                    ));
                }
            }
        }
    }
    found.sort();
    found
}

/// What each of the platform's models and their door are scraped at.
fn scraped() -> Vec<(String, String, u64)> {
    let team = "tenir-models-support".to_owned();
    let mut expected = vec![("tenir-models".to_owned(), "door".to_owned(), 8090)];
    for version in [
        "support-assistant-5e4673b0",
        "support-assistant-fa78ff25",
        "triage-9667cf89",
    ] {
        expected.push((team.clone(), version.to_owned(), 8000));
        expected.push((team.clone(), format!("{version}-router"), 9090));
    }
    expected
}

#[test]
fn what_it_scrapes_lets_it_in() {
    let objects = all(&rendered(true, false));
    assert_eq!(admits(&objects, "tenir-prometheus"), scraped());
    let bound: Vec<_> = objects
        .iter()
        .filter(|o| o["kind"] == "RoleBinding" && o["roleRef"]["name"] == "tenir-prometheus-models")
        .map(|o| {
            (
                o["metadata"]["namespace"].clone(),
                o["subjects"][0]["name"].clone(),
                o["subjects"][0]["namespace"].clone(),
            )
        })
        .collect();
    assert_eq!(bound.len(), 2, "{bound:?}");
    assert!(bound.iter().any(|b| b.0 == "tenir-models"));
    assert!(bound.iter().any(|b| b.0 == "tenir-models-support"));
    assert!(
        bound
            .iter()
            .all(|b| b.1 == "prometheus" && b.2 == "tenir-prometheus")
    );
    // The routers' pods have the label and declare the port that it looks for.
    let routers: Vec<_> = objects
        .iter()
        .filter(|o| {
            o["kind"] == "Deployment" && o["metadata"]["namespace"] == "tenir-models-support"
        })
        .collect();
    assert_eq!(routers.len(), 3);
    for router in routers {
        let template = &router["spec"]["template"];
        let label = template["metadata"]["labels"]["app.kubernetes.io/name"]
            .as_str()
            .unwrap();
        assert!(label.ends_with("-router"), "{label}");
        assert!(
            template["spec"]["containers"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|c| c["ports"].as_array().into_iter().flatten())
                .any(|p| p["containerPort"] == 9090)
        );
    }
}

/// The cluster's own is let in at the same places, and where the charter names
/// it, no other is, whatever the platform holds.
#[test]
fn the_cluster_s_own_comes_first() {
    for own in [false, true] {
        let objects = all(&rendered(own, true));
        assert_eq!(admits(&objects, "monitoring"), scraped(), "{own}");
        assert_eq!(admits(&objects, "tenir-prometheus"), [], "{own}");
    }
}

#[test]
fn without_one_nothing_names_it() {
    for object in all(&rendered(false, false)) {
        let text = object.to_string();
        assert!(!text.contains("tenir-prometheus"), "{object}");
        assert!(!text.contains("monitoring"), "{object}");
    }
}
