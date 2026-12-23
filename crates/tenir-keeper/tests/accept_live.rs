// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Acceptance and materialising, as a scenario on the local host against a
//! cluster with a platform. alice's accepted workload merges; the keeper
//! wraps its image and opens the change that places it; growth is a new
//! team, so the gate waits for ops; once ops approve, the keeper merges it,
//! its objects apply, and AX holds its gateway.
//!
//! `TENIR_TEST_KUBECONFIG` and `TENIR_TEST_CONTEXT` name the cluster,
//! `TENIR_TEST_AX` AX's address as this machine reaches it,
//! `TENIR_TEST_TENIR_IMAGE` a Tenir image with this checkout's wrap,
//! `TENIR_TEST_WORKLOAD_IMAGE` the workload's image pinned by digest,
//! `TENIR_TEST_REGISTRY_PATH` the charter's registry and
//! `TENIR_TEST_WRAP_ENDPOINT` and `TENIR_TEST_HOST_ENDPOINT` where the trial's
//! Jobs and this machine reach a registry, as in `trial_live.rs`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use k8s_openapi::ByteString;
use k8s_openapi::api::core::v1::Secret;
use kube::api::{Api, DeleteParams, PostParams};
use kube::config::{KubeConfigOptions, Kubeconfig};
use tempfile::TempDir;
use tenir_ax::{Ax, AxApi};
use tenir_cluster::{Reader, Scope, Writer};
use tenir_githost::local::{GateFn, LocalHost};
use tenir_githost::repo::Identity;
use tenir_githost::{Files, Gate, GitHost, NewChange, State};
use tenir_keeper::ax_sync::AxAt;
use tenir_keeper::trial::{ClusterTrials, TrialSettings};
use tenir_keeper::{GitDir, Keeper, Status};
use tenir_packs::Index;
use tenir_packs::render::{ArgoCd, render};
use tenir_record::{Name, Snapshot};

/// The gate as `tenir verify` runs it, on the two revisions of the bare repository.
fn gate() -> Box<GateFn> {
    Box::new(|input| {
        let packs = Index::builtin().unwrap();
        let asked = tenir_packs::gate::Asked {
            actor: input.actor,
            pushers: Some(input.pushers),
            approvals: input.approvals,
            now: tenir_keeper::now(),
        };
        let report = match tenir_packs::gate::judge(
            input.repository,
            &input.base.0,
            &input.head.0,
            asked,
            &packs,
            &|_, _| Vec::new(),
        ) {
            Ok(report) => report,
            Err(summary) => return Gate::Failed { summary },
        };
        if report.passed {
            Gate::Passed
        } else {
            Gate::Failed {
                summary: report.to_text(),
            }
        }
    })
}

/// The built tree, with the cluster's registry and its tree rendered again.
fn base(registry: &str) -> Files {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let relative = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(relative, std::fs::read(&path).unwrap());
            }
        }
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees/built");
    let mut files = BTreeMap::new();
    walk(&root, &root, &mut files);
    let charter = String::from_utf8(files["charter/lab.yaml"].clone())
        .unwrap()
        .replace(
            "registry: ghcr.io/acme/agents",
            &format!("registry: {registry}"),
        )
        .replace("growth: [alice, bob]", "growth: [alice]")
        .replace(
            "draft: { cpu: \"1\", memory: 2Gi",
            "draft: { cpu: 250m, memory: 256Mi",
        );
    files.insert("charter/lab.yaml".into(), charter.into_bytes());
    files.retain(|path, _| !path.starts_with("workloads/"));
    files.retain(|path, _| {
        !(path.starts_with("platform/lab/") && path != "platform/lab/platform.yaml")
    });
    let (record, errors) = Snapshot::from_files(files.clone());
    assert!(errors.is_empty(), "{errors:#?}");
    let tree = render(
        &record,
        &Name::new("lab").unwrap(),
        &Index::builtin().unwrap(),
        &ArgoCd,
    )
    .unwrap();
    for (path, bytes) in tree.files {
        files.insert(path.to_string(), bytes);
    }
    files.into_iter().map(|(k, v)| (k, Some(v))).collect()
}

fn kubectl(kubeconfig: &str, context: &str, args: &[&str], stdin: Option<&[u8]>) -> String {
    use std::io::Write as _;
    let mut child = Command::new("kubectl")
        .args(["--kubeconfig", kubeconfig, "--context", context])
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("kubectl");
    if let Some(input) = stdin {
        child.stdin.take().unwrap().write_all(input).unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "kubectl {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[ignore = "live: suite/live.sh runs it against the suite's cluster"]
#[tokio::test]
async fn an_accepted_workload_is_placed_after_ops_approve_its_new_team() {
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let (
        Some(kubeconfig),
        Some(context),
        Some(ax),
        Some(tenir),
        Some(image),
        Some(registry),
        Some(endpoint),
    ) = (
        var("TENIR_TEST_KUBECONFIG"),
        var("TENIR_TEST_CONTEXT"),
        var("TENIR_TEST_AX"),
        var("TENIR_TEST_TENIR_IMAGE"),
        var("TENIR_TEST_WORKLOAD_IMAGE"),
        var("TENIR_TEST_REGISTRY_PATH"),
        var("TENIR_TEST_WRAP_ENDPOINT"),
    )
    else {
        panic!(
            "TENIR_TEST_KUBECONFIG, _CONTEXT, _AX, _TENIR_IMAGE, _WORKLOAD_IMAGE, _REGISTRY_PATH or _WRAP_ENDPOINT is not set: suite/live.sh sets it"
        );
    };
    let options = KubeConfigOptions {
        context: Some(context.clone()),
        ..KubeConfigOptions::default()
    };
    tenir_cluster::tls();
    let admin = kube::Client::try_from(
        kube::Config::from_custom_kubeconfig(Kubeconfig::read_from(&kubeconfig).unwrap(), &options)
            .await
            .unwrap(),
    )
    .unwrap();
    let mut secret: Secret = serde_json::from_value(serde_json::json!({
        "metadata": { "name": "tenir-registry-push" }, "type": "kubernetes.io/dockerconfigjson",
    }))
    .unwrap();
    secret.data = Some(
        [(
            ".dockerconfigjson".to_owned(),
            ByteString(br#"{"auths":{}}"#.to_vec()),
        )]
        .into(),
    );
    let secrets: Api<Secret> = Api::namespaced(admin.clone(), "tenir-system");
    let _ = secrets.create(&PostParams::default(), &secret).await;

    let dir = TempDir::new().unwrap();
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    let host =
        LocalHost::create(dir.path(), &base(&registry), "tenir[bot]", identity, gate()).unwrap();
    let workload = format!(
        "kind: Workload\nversion: v1alpha1\ntype: task\nteam: growth\nimage: {image}\nrun: {{ finishWithin: 5m }}\nreach: {{ hosts: [api.github.com] }}\nallocation: {{ cpu: 250m, memory: 256Mi, atOnce: 1 }}\n"
    );
    let declared = host
        .open_change_as(
            NewChange {
                branch: "declare/growth/notes".into(),
                title: "Declare growth/notes".into(),
                body: String::new(),
                files: [(
                    "workloads/growth/notes/workload.yaml".to_owned(),
                    Some(workload.into_bytes()),
                )]
                .into(),
            },
            "alice",
        )
        .unwrap();
    let status = host.change(&declared).await.unwrap();
    assert_eq!(
        status.gate,
        Gate::Passed,
        "alice may accept growth's workload: {:?}",
        status.gate
    );
    host.merge(&declared).await.expect("accepted");

    let kube = Path::new(&kubeconfig);
    let mut settings = TrialSettings::new(tenir, ax.clone());
    settings.job_ax = "http://ax-server.ax-system.svc:8080".into();
    let endpoints = |list: &str| list.split(',').map(|e| e.parse().unwrap()).collect();
    settings.job_endpoints = endpoints(&endpoint);
    if let Some(here) = var("TENIR_TEST_HOST_ENDPOINT") {
        settings.endpoints = endpoints(&here);
    }
    let trials = ClusterTrials {
        reader: Reader::from_kubeconfig(kube, Some(&context)).await.unwrap(),
        writer: Writer::from_kubeconfig(kube, Some(&context), Scope::tenir())
            .await
            .unwrap(),
        settings,
    };
    let source = GitDir(host.repository().to_owned());
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    )
    .with_trials(std::sync::Arc::new(trials))
    .with_ax(std::sync::Arc::new(AxAt(ax.clone())));

    let mut placing = None;
    for _ in 0..60 {
        match keeper.tick().await {
            Status::Opened { change, title } => {
                eprintln!("opened #{change}: {title}");
                placing = Some(change);
                break;
            }
            other => eprintln!("{other:?}"),
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    let placing = placing.expect("the placement opened");
    let waiting = keeper.tick().await;
    assert!(
        matches!(&waiting, Status::Waiting { change, .. } if *change == placing),
        "{waiting:?}"
    );
    let open = keeper.host.all_open_changes().await.unwrap();
    let pull = open.iter().find(|c| c.change.number == placing).unwrap();
    assert!(
        matches!(&pull.gate, Gate::Failed { summary } if summary.contains("authority.team is ask")),
        "a new team waits for ops: {:?}",
        pull.gate
    );
    keeper.host.approve(&pull.change, "avery").unwrap();
    let merged = keeper.tick().await;
    assert!(matches!(merged, Status::Merged { .. }), "{merged:?}");
    assert_eq!(
        keeper.host.change(&pull.change).await.unwrap().state,
        State::Merged
    );

    // The engine applies what merged; here, the team's and the workload's objects.
    let head = keeper.host.head().await.unwrap();
    let (main, errors) = Snapshot::from_git(keeper.host.repository(), &head.0).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    for path in [
        "platform/lab/system/tenir-runs-growth/runs.yaml",
        "platform/lab/system/tenir-runs-growth/workers.yaml",
        "platform/lab/apps/growth/notes.yaml",
    ] {
        let bytes = main
            .files
            .get(path)
            .unwrap_or_else(|| panic!("{path} merged"));
        kubectl(
            &kubeconfig,
            &context,
            &["apply", "--server-side", "-f", "-"],
            Some(bytes),
        );
    }
    let cronjob = kubectl(
        &kubeconfig,
        &context,
        &[
            "-n",
            "tenir-runs-growth",
            "get",
            "cronjob",
            "notes",
            "-o",
            "jsonpath={.spec.suspend}",
        ],
        None,
    );
    assert_eq!(cronjob, "true", "on demand");

    let synced = keeper.tick().await;
    eprintln!("{synced:?}");
    let client = Ax::connect(&ax).await.unwrap();
    let gateway = client
        .gateway("growth", "notes")
        .await
        .unwrap()
        .expect("AX holds the gateway");
    assert_eq!(gateway.https_hosts, ["api.github.com"]);

    let _ = client.delete_gateway("growth", "notes").await;
    kubectl(
        &kubeconfig,
        &context,
        &["delete", "namespace", "tenir-runs-growth", "--wait=false"],
        None,
    );
    kubectl(
        &kubeconfig,
        &context,
        &[
            "-n",
            "tenir-workers",
            "delete",
            "role,rolebinding",
            "tenir-run-driver-growth",
        ],
        None,
    );
    let _ = secrets
        .delete("tenir-registry-push", &DeleteParams::default())
        .await;
}
