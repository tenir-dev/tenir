// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A declaration tried and drafted on a cluster with a platform: the image
//! is wrapped by a Job, run once by the run driver as a Job, and the card,
//! with the completed file in it, lands on the pull request. Tenir pushes
//! nothing onto the pull request.
//!
//! `TENIR_TEST_KUBECONFIG` and `TENIR_TEST_CONTEXT` name the cluster,
//! `TENIR_TEST_AX` AX's address as this machine reaches it, such as
//! `http://127.0.0.1:18080` through a port-forward, `TENIR_TEST_TENIR_IMAGE`
//! a Tenir image with this checkout's run driver and wrap, and
//! `TENIR_TEST_TRIAL_IMAGE` the image to declare. `TENIR_TEST_REGISTRY_PATH`
//! is the charter's registry, under a name that a worker's own pod reaches it
//! by. `TENIR_TEST_WRAP_ENDPOINT` says where the trial's Jobs reach a
//! registry, such as `localhost:5001=http://kind-registry:5000`, with a comma
//! between two, and `TENIR_TEST_HOST_ENDPOINT` where this machine does.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use k8s_openapi::ByteString;
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{Secret, ServiceAccount};
use k8s_openapi::api::rbac::v1::{Role, RoleBinding};
use kube::api::{Api, DeleteParams, ListParams, PostParams};
use kube::config::{KubeConfigOptions, Kubeconfig};
use tempfile::TempDir;
use tenir_cluster::{Reader, Scope, Writer};
use tenir_githost::local::LocalHost;
use tenir_githost::repo::Identity;
use tenir_githost::{Gate, GitHost, NewChange};
use tenir_keeper::declare::DRAFTING;
use tenir_keeper::draft::DRAFTED;
use tenir_keeper::trial::{ClusterTrials, DECLARATION_LABEL, TrialSettings};
use tenir_keeper::{GitDir, Keeper};
use tenir_packs::Index;
use tenir_record::Name;
use tenir_record::workload::{Completeness, Workload};

const NAMESPACE: &str = "tenir-system";
const POOL: &str = "tenir-workers";

fn record(registry: &str, tenir: &str) -> BTreeMap<String, Option<Vec<u8>>> {
    let charter = format!(
        "kind: Charter
version: v1alpha1
cluster: lab
bot: tenir[bot]
people:
  ops: [avery]
  teams:
    growth: [alice]
mayRun:
  - {{ type: task, sandbox: gvisor }}
allocations:
  growth: {{ cpu: \"2\", memory: 4Gi, atOnce: 2 }}
  draft: {{ cpu: 250m, memory: 256Mi, atOnce: 1, expiresAfter: 72h }}
reach:
  growth: {{ hosts: [api.github.com] }}
mustReuse:
  registry: {registry}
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
    );
    let platform = format!(
        "kind: Platform
version: v1alpha1
cluster: lab
release: 0.3.0
components:
  - name: agent-substrate
    pack: agent-substrate
    version: v1.0.1
    reason: Tasks run in gVisor sandboxes on Agent Substrate.
  - name: {POOL}
    pack: worker-pool
    version: v1.0.1
    parameters: {{ size: 2, workerCpu: \"1\", workerMemory: 2Gi }}
    reason: The trial's run.
  - name: ax
    pack: ax
    version: 28c414720e32
    parameters: {{ tenirImage: \"{tenir}\" }}
    reason: Tasks are AX tasks.
"
    );
    [
        ("charter/lab.yaml".to_owned(), Some(charter.into_bytes())),
        (
            "platform/lab/platform.yaml".to_owned(),
            Some(platform.into_bytes()),
        ),
    ]
    .into()
}

/// The trial's account and access, and a push credential with no secret
/// in it, as the tenir and worker-pool packs and ops would make them.
async fn prepare(admin: &kube::Client) {
    let create = PostParams::default();
    let ok = |r: Result<(), kube::Error>| match r {
        Ok(()) => {}
        Err(kube::Error::Api(e)) if e.code == 409 => {}
        Err(e) => panic!("{e}"),
    };
    let account: ServiceAccount =
        serde_json::from_value(serde_json::json!({ "metadata": { "name": "tenir-trial" } }))
            .unwrap();
    ok(Api::<ServiceAccount>::namespaced(admin.clone(), NAMESPACE)
        .create(&create, &account)
        .await
        .map(drop));
    for (namespace, rules) in [
        (
            NAMESPACE,
            serde_json::json!([{ "apiGroups": ["batch"], "resources": ["jobs"], "verbs": ["get", "patch"] }]),
        ),
        (
            POOL,
            serde_json::json!([
                { "apiGroups": [""], "resources": ["pods"], "verbs": ["list", "get"] },
                { "apiGroups": [""], "resources": ["pods/log"], "verbs": ["get"] },
            ]),
        ),
    ] {
        let role: Role = serde_json::from_value(serde_json::json!({
            "metadata": { "name": "tenir-trial" }, "rules": rules,
        }))
        .unwrap();
        ok(Api::<Role>::namespaced(admin.clone(), namespace)
            .create(&create, &role)
            .await
            .map(drop));
        let binding: RoleBinding = serde_json::from_value(serde_json::json!({
            "metadata": { "name": "tenir-trial" },
            "roleRef": { "apiGroup": "rbac.authorization.k8s.io", "kind": "Role", "name": "tenir-trial" },
            "subjects": [{ "kind": "ServiceAccount", "name": "tenir-trial", "namespace": NAMESPACE }],
        }))
        .unwrap();
        ok(Api::<RoleBinding>::namespaced(admin.clone(), namespace)
            .create(&create, &binding)
            .await
            .map(drop));
    }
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
    ok(Api::<Secret>::namespaced(admin.clone(), NAMESPACE)
        .create(&create, &secret)
        .await
        .map(drop));
    // A pull request number starts again with every local host.
    let jobs: Api<Job> = Api::namespaced(admin.clone(), NAMESPACE);
    let params = ListParams::default().labels(DECLARATION_LABEL);
    for job in jobs.list(&params).await.unwrap().items {
        let name = job.metadata.name.unwrap_or_default();
        let _ = jobs.delete(&name, &DeleteParams::background()).await;
    }
}

#[ignore = "live: suite/live.sh runs it against the suite's cluster"]
#[tokio::test]
async fn a_declaration_is_wrapped_tried_and_drafted() {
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
        var("TENIR_TEST_TRIAL_IMAGE"),
        var("TENIR_TEST_REGISTRY_PATH"),
        var("TENIR_TEST_WRAP_ENDPOINT"),
    )
    else {
        panic!(
            "TENIR_TEST_KUBECONFIG, _CONTEXT, _AX, _TENIR_IMAGE, _TRIAL_IMAGE, _REGISTRY_PATH or _WRAP_ENDPOINT is not set: suite/live.sh sets it"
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
    prepare(&admin).await;

    let dir = TempDir::new().unwrap();
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    let host = LocalHost::create(
        dir.path(),
        &record(&registry, &tenir),
        "tenir[bot]",
        identity,
        Box::new(|_| Gate::Pending),
    )
    .unwrap();
    let declared = format!(
        "kind: Workload\nversion: v1alpha1\ntype: task\nteam: growth\nimage: {image}\nreach: {{ hosts: [api.github.com] }}\n"
    );
    let change = host
        .open_change_as(
            NewChange {
                branch: "declare/growth/notes".into(),
                title: "Declare growth/notes".into(),
                body: String::new(),
                files: [(
                    "workloads/growth/notes/workload.yaml".to_owned(),
                    Some(declared.into_bytes()),
                )]
                .into(),
            },
            "alice",
        )
        .unwrap();

    let kubeconfig = Path::new(&kubeconfig);
    let mut settings = TrialSettings::new(tenir, ax);
    settings.job_ax = "http://ax-server.ax-system.svc:8080".into();
    let endpoints = |list: &str| list.split(',').map(|e| e.parse().unwrap()).collect();
    settings.job_endpoints = endpoints(&endpoint);
    if let Some(here) = var("TENIR_TEST_HOST_ENDPOINT") {
        settings.endpoints = endpoints(&here);
    }
    let trials = ClusterTrials {
        reader: Reader::from_kubeconfig(kubeconfig, Some(&context))
            .await
            .unwrap(),
        writer: Writer::from_kubeconfig(kubeconfig, Some(&context), Scope::tenir())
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
    .with_trials(std::sync::Arc::new(trials));

    let mut card = None;
    for _ in 0..90 {
        let status = keeper.tick().await;
        let comments = keeper.host.comments(&change).await.unwrap();
        if let Some(found) = comments.iter().find(|c| c.body.contains(DRAFTED)) {
            card = Some(found.body.clone());
            break;
        }
        eprintln!("{status:?}");
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    let comments = keeper.host.comments(&change).await.unwrap();
    assert!(
        comments.iter().any(|c| c.body.contains(DRAFTING)),
        "{comments:#?}"
    );
    let card = card.unwrap_or_else(|| panic!("no card: {comments:#?}"));
    eprintln!("{card}");
    assert!(card.contains("notes · proposed"), "{card}");
    assert!(card.contains("Measured:        ready after"), "{card}");
    assert!(card.contains("exit code 0"), "{card}");
    assert!(card.contains("token spend, which is not capped"), "{card}");

    let head = keeper.host.change(&change).await.unwrap().head;
    let (record, errors) =
        tenir_record::Snapshot::from_git(keeper.host.repository(), &head.0).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    let declared: &Workload = &record.workload("growth", "notes").unwrap().workload;
    assert_eq!(
        declared.completeness(0),
        Completeness::Declared,
        "the pull request is still alice's alone: {declared:#?}"
    );
    let draft = tenir_githost::drafted::Draft::read(&card).expect("the card holds the draft");
    assert_eq!(draft.on, head);
    let text = &draft.files["workloads/growth/notes/workload.yaml"];
    let drafted: Workload =
        tenir_record::parse::from_yaml(std::str::from_utf8(text).unwrap()).unwrap();
    let drafted = &drafted;
    assert_eq!(drafted.completeness(0), Completeness::Draft, "{drafted:#?}");
    assert!(
        drafted.image.as_ref().unwrap().digest().is_some(),
        "pinned: {:?}",
        drafted.image
    );
    let left = Api::<Job>::namespaced(admin.clone(), NAMESPACE)
        .list(&ListParams::default().labels(&format!("{DECLARATION_LABEL}={}", change.number)))
        .await
        .unwrap();
    assert!(left.items.is_empty(), "the trial's Jobs are cleaned up");
    let _ = Api::<Secret>::namespaced(admin, NAMESPACE)
        .delete("tenir-registry-push", &DeleteParams::default())
        .await;
}
