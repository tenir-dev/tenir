// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! AX's objects follow the record, against AX on a cluster: `TENIR_TEST_AX`
//! names AX's address, such as `http://127.0.0.1:18080` through a
//! port-forward. A workload's gateway is added, changed and removed through
//! the record alone, and a changed one holds the door's rule, which puts a
//! token for the calling actor into its calls to the agents it reaches.
//!
//! It runs only in a release's acceptance, where suite/acceptance.sh calls
//! suite/live.sh after the scenarios, not in an ordinary run of the suite.

use std::collections::BTreeMap;

use tenir_ax::{Ax, AxApi, Credential, Gateway, Injection};
use tenir_keeper::ax_sync::sync;
use tenir_packs::render::door;
use tenir_record::{Name, Snapshot};

const TEAM: &str = "tenirsync";

fn charter() -> String {
    format!(
        "kind: Charter
version: v1alpha1
cluster: lab
bot: tenir[bot]
people:
  ops: [avery]
  teams:
    {TEAM}: [alice]
mayRun:
  - {{ type: task, sandbox: gvisor }}
authority:
  workload-same-version: alone
  platform-patch: alone
  platform-upgrade: ask
  platform-install: ask
  platform-swap: ask
  platform-remove: ask
  reach: ask
  allocation: ask
  team: ask
"
    )
}

fn record(ax: &[(&str, String)]) -> Snapshot {
    let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    files.insert("charter/lab.yaml".into(), charter().into_bytes());
    for (path, text) in ax {
        files.insert(format!("platform/lab/ax/{path}"), text.clone().into_bytes());
    }
    let (record, errors) = Snapshot::from_files(files);
    assert!(errors.is_empty(), "{errors:#?}");
    record
}

fn gateway(hosts: &[&str], injected: bool) -> String {
    let mut egress = String::new();
    if injected {
        egress.push_str(
            "  - https:
      hostnames: [api.openai.com]
      effects:
        replaceHeaders:
        - header: Authorization
          prefix: \"Bearer \"
          credentialUri: ate-secret://k8s.io/default/tenir-runs-tenirsync/tenirsync-openai/token
",
        );
    }
    egress.push_str(&format!(
        "  - https:\n      hostnames: [{}]\n",
        hosts.join(", ")
    ));
    if injected {
        // The door's rule as the renderer gives it to a task that names
        // reach.agents: JSON is YAML too.
        egress.push_str(&format!("  - {}\n", door::egress_rule()));
    }
    format!(
        "apiVersion: ax.io/v1alpha1\nkind: Gateway\nmetadata:\n  name: notes\n  atespace: {TEAM}\nspec:\n  egress:\n{egress}"
    )
}

fn workspace() -> String {
    format!(
        "apiVersion: ax.io/v1alpha1\nkind: Workspace\nmetadata:\n  name: notes-0a1b2c3d4e\n  atespace: {TEAM}\nspec:\n  setup:\n    git:\n    - name: app\n      repo: https://github.com/acme/app.git\n      dir: app\n"
    )
}

#[ignore = "live: suite/live.sh runs it against the suite's cluster"]
#[tokio::test]
async fn a_workload_s_gateway_is_added_changed_and_removed() {
    let Ok(endpoint) = std::env::var("TENIR_TEST_AX") else {
        panic!("TENIR_TEST_AX is not set: suite/live.sh sets it");
    };
    let ax = Ax::connect(&endpoint).await.expect("AX answers");
    let lab = Name::new("lab").unwrap();

    let added = record(&[
        (
            "gateways/tenirsync-notes.yaml",
            gateway(&["api.github.com"], false),
        ),
        ("workspaces/tenirsync-notes.yaml", workspace()),
    ]);
    let synced = sync(&ax, &added, &lab).await;
    assert!(synced.failed.is_empty(), "{synced:?}");
    assert!(
        synced.ensured.contains(&format!("gateway {TEAM}/notes")),
        "{synced:?}"
    );
    assert!(
        synced
            .ensured
            .contains(&format!("workspace {TEAM}/notes-0a1b2c3d4e")),
        "{synced:?}"
    );
    let found = ax
        .gateway(TEAM, "notes")
        .await
        .unwrap()
        .expect("the gateway");
    assert_eq!(found.https_hosts, ["api.github.com"]);
    assert!(
        ax.list_workspaces(TEAM)
            .await
            .unwrap()
            .contains(&"notes-0a1b2c3d4e".to_owned())
    );
    let again = sync(&ax, &added, &lab).await;
    assert!(again.is_empty(), "nothing to do the second time: {again:?}");

    let changed = record(&[
        (
            "gateways/tenirsync-notes.yaml",
            gateway(&["api.github.com", "github.com"], true),
        ),
        ("workspaces/tenirsync-notes.yaml", workspace()),
    ]);
    let synced = sync(&ax, &changed, &lab).await;
    assert_eq!(
        synced.ensured,
        [format!("gateway {TEAM}/notes")],
        "{synced:?}"
    );
    let found = ax
        .gateway(TEAM, "notes")
        .await
        .unwrap()
        .expect("the gateway");
    let door_full = format!("{}.cluster.local", door::HOST);
    assert_eq!(
        found,
        Gateway {
            atespace: TEAM.into(),
            name: "notes".into(),
            https_hosts: vec!["api.github.com".into(), "github.com".into()],
            injected: [
                (
                    "api.openai.com",
                    Credential::Uri(
                        "ate-secret://k8s.io/default/tenir-runs-tenirsync/tenirsync-openai/token"
                            .into()
                    )
                ),
                (door::HOST, door_token()),
                (door_full.as_str(), door_token()),
            ]
            .into_iter()
            .map(|(host, credential)| Injection {
                host: host.to_owned(),
                header: "Authorization".into(),
                prefix: "Bearer ".into(),
                credential,
            })
            .collect(),
        }
    );
    let again = sync(&ax, &changed, &lab).await;
    assert!(
        again.is_empty(),
        "AX gives the door's rule back as it was put, so nothing is left to do: {again:?}"
    );

    let removed = record(&[]);
    let synced = sync(&ax, &removed, &lab).await;
    assert!(synced.failed.is_empty(), "{synced:?}");
    assert!(
        synced.deleted.contains(&format!("gateway {TEAM}/notes")),
        "{synced:?}"
    );
    assert!(
        synced
            .deleted
            .contains(&format!("workspace {TEAM}/notes-0a1b2c3d4e")),
        "{synced:?}"
    );
    assert_eq!(ax.gateway(TEAM, "notes").await.unwrap(), None);
    assert!(ax.list_workspaces(TEAM).await.unwrap().is_empty());
}

/// What the door's rule puts into `Authorization`: a token for the actor
/// that calls, for the door's audience.
fn door_token() -> Credential {
    Credential::ActorToken {
        audiences: vec![door::AUDIENCE.to_owned()],
        expiration_seconds: i64::from(door::ACTOR_TOKEN_SECONDS),
    }
}
