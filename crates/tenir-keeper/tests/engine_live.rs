// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! An engine job on a cluster: its pod has the model key and no cluster
//! rights, it cannot reach the Kubernetes API or AX, and its answer arrives
//! and is validated. The model is a stand-in on this machine, and so are the
//! keeper's endpoints; the pods reach both at Docker Desktop's address for
//! the host, which the `tenir` pack's NetworkPolicy lets through as an extra
//! CIDR, as ops would for a model on a private network.
//!
//! `TENIR_TEST_KUBECONFIG` and `TENIR_TEST_CONTEXT` name a kind cluster with
//! a platform, `TENIR_TEST_TENIR_IMAGE` an image with `tenir engine-job`,
//! and `TENIR_TEST_WORKLOAD_IMAGE` an image with Python, for the probe.

use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tenir_cluster::{Scope, Writer};
use tenir_engine::jobs::ExplainInput;
use tenir_engine::{Engine, Job, Limits, Output};
use tenir_keeper::engine_jobs::{ClusterEngine, Pending, router};
use tenir_packs::Index;
use tenir_packs::render::{ArgoCd, render};
use tenir_record::platform::{Component, Parameter, Platform, PlatformKind};
use tenir_record::{Name, RecordPath, Snapshot, Version};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// A made-up token, written backwards so that no scanner takes the source
/// for a leak.
fn planted() -> String {
    "4eU2aY0gP5fJ7dH3cK9bV1xT6sN2wL4qZm8R_phg"
        .chars()
        .rev()
        .collect()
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
        .unwrap();
    if let Some(stdin) = stdin {
        child.stdin.take().unwrap().write_all(stdin).unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "kubectl {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Answers the first request with a call to `get_evidence`, then with the
/// explanation, keeping every request.
#[derive(Clone)]
struct Standin(Arc<Mutex<Vec<Value>>>);

fn chunk(delta: Value, finish: Option<&str>) -> String {
    let mut chunk = json!({
        "id": "chatcmpl-standin", "object": "chat.completion.chunk", "created": 1,
        "model": "standin-model",
        "choices": [{ "index": 0, "delta": delta, "logprobs": null, "finish_reason": finish }],
    });
    if finish.is_some() {
        chunk["usage"] =
            json!({ "prompt_tokens": 10, "completion_tokens": 10, "total_tokens": 20 });
    }
    format!("data: {chunk}\n\n")
}

impl Respond for Standin {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&request.body).unwrap_or_default();
        let answered = body["messages"]
            .as_array()
            .map_or(0, |m| m.iter().filter(|m| m["role"] == "assistant").count());
        self.0.lock().unwrap().push(body);
        let events = if answered == 0 {
            chunk(
                json!({ "role": "assistant", "content": null, "tool_calls": [{
                    "index": 0, "id": "call_1", "type": "function",
                    "function": { "name": "get_evidence", "arguments": "{}" } }] }),
                None,
            ) + &chunk(json!({}), Some("tool_calls"))
        } else {
            let answer = json!({ "cause": "The agent stops with 3.",
                "explanation": "Its run asked for a file it does not have." })
            .to_string();
            chunk(json!({ "role": "assistant", "content": answer }), None)
                + &chunk(json!({}), Some("stop"))
        };
        ResponseTemplate::new(200)
            .insert_header("content-type", "text/event-stream")
            .set_body_string(events + "data: [DONE]\n\n")
    }
}

/// The `tenir` pack's engine objects, as `tenir install` renders them, with
/// the host's address as an extra CIDR at `ports`.
fn engine_objects(host: &str, ports: &str) -> Vec<u8> {
    let lab = Name::new("lab").unwrap();
    let packs = Index::builtin().unwrap();
    let tenir = packs.get("tenir").unwrap();
    let mut record = Snapshot::default();
    record.platforms.insert(
        lab.clone(),
        Platform {
            kind: PlatformKind::Platform,
            version: Version::V1alpha1,
            cluster: lab.clone(),
            release: env!("CARGO_PKG_VERSION").to_owned(),
            build: None,
            components: vec![Component {
                name: tenir.name.clone(),
                pack: tenir.name.clone(),
                version: tenir.pin.version().to_owned(),
                parameters: [
                    (
                        "recordRepository".to_owned(),
                        Parameter::Text("https://github.com/acme/record.git".into()),
                    ),
                    (
                        "engineModelCidrs".to_owned(),
                        Parameter::Text(format!("{host}/32")),
                    ),
                    ("engineModelPorts".to_owned(), Parameter::Text(ports.into())),
                ]
                .into(),
                reason: "the engine's objects".into(),
                workloads: Vec::new(),
                pin: None,
                change: None,
            }],
            workloads: Vec::new(),
            agents: Vec::new(),
            models: Vec::new(),
            retired_models: Vec::new(),
            former_callers: Vec::new(),
            services: Vec::new(),
        },
    );
    let tree = render(&record, &lab, &packs, &ArgoCd).unwrap();
    tree.files
        .iter()
        .find(|(path, _)| {
            matches!(path, RecordPath::Generated { .. })
                && path.to_string().ends_with("/tenir/engine.yaml")
        })
        .map(|(_, bytes)| bytes.clone())
        .expect("the pack renders engine.yaml")
}

#[ignore = "live: suite/live.sh runs it against the suite's cluster"]
#[tokio::test(flavor = "multi_thread")]
async fn an_engine_job_reaches_only_the_keeper_and_its_model_and_its_answer_is_validated() {
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let (Some(kubeconfig), Some(context), Some(image), Some(probe)) = (
        var("TENIR_TEST_KUBECONFIG"),
        var("TENIR_TEST_CONTEXT"),
        var("TENIR_TEST_TENIR_IMAGE"),
        var("TENIR_TEST_WORKLOAD_IMAGE"),
    ) else {
        panic!(
            "TENIR_TEST_KUBECONFIG, _CONTEXT, _TENIR_IMAGE or _WORKLOAD_IMAGE is not set: suite/live.sh sets it"
        );
    };
    // rustls 0.23.48 deprecates ring for its lack of post-quantum key exchange; Tenir keeps ring.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let k = |args: &[&str], stdin: Option<&[u8]>| kubectl(&kubeconfig, &context, args, stdin);
    // Where pods reach this machine: Docker on a desktop names it, and on
    // Linux it is the gateway of the node's network.
    let node = format!("{}-control-plane", context.trim_start_matches("kind-"));
    let ask = |args: &[&str]| {
        let out = Command::new("docker")
            .args(["exec", &node])
            .args(args)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let named = ask(&["getent", "ahostsv4", "host.docker.internal"]);
    let route = ask(&["ip", "-4", "route", "show", "default"]);
    let host = named
        .split_whitespace()
        .next()
        .or_else(|| route.split_whitespace().skip_while(|w| *w != "via").nth(1))
        .expect("the node knows no way to this machine")
        .to_owned();

    // The model's stand-in and the keeper's endpoints, on every interface:
    // the engine's pods may reach their two ports of this machine.
    let listener = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
    let endpoints = tokio::net::TcpListener::bind("0.0.0.0:0").await.unwrap();
    let ports = format!(
        "{},{}",
        listener.local_addr().unwrap().port(),
        endpoints.local_addr().unwrap().port()
    );
    let apply = ["apply", "--server-side", "--force-conflicts", "-f", "-"];
    k(&apply, Some(&engine_objects(&host, &ports)));

    let requests = Arc::new(Mutex::new(Vec::new()));
    let standin = MockServer::builder().listener(listener).start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(Standin(requests.clone()))
        .mount(&standin)
        .await;
    let model = format!("http://{host}:{}/v1", standin.address().port());
    let secret = format!(
        "apiVersion: v1\nkind: Secret\nmetadata: {{ name: tenir-engine-model, namespace: tenir-system }}\nstringData: {{ key: sk-dummy-tenir, url: \"{model}\", model: standin-model }}\n"
    );
    k(&apply, Some(secret.as_bytes()));
    let pending = Pending::default();
    let keeper = format!("http://{host}:{}", endpoints.local_addr().unwrap().port());
    let app = router(pending.clone());
    tokio::spawn(async move { axum::serve(endpoints, app).await.unwrap() });

    // The pod cannot reach the API or AX; it can reach the keeper. Tenir's
    // namespace enforces the restricted Pod Security level. A cluster may let a
    // new pod through until its network has read the policy, so what must be
    // closed gets 30 s to close, and the output says how long it was open.
    let program = format!(
        r#"import socket, time
def ask(h, p):
    try:
        socket.create_connection((h, p), 3).close()
        return 'open'
    except OSError as e:
        return 'closed ' + str(e)
start = time.time()
for h, p in [('kubernetes.default.svc', 443), ('ax-server.ax-system.svc', 8080)]:
    while (seen := ask(h, p)) == 'open' and time.time() - start < 30:
        print('for', round(time.time() - start, 1), 's, a connection went through to', h)
        time.sleep(0.5)
    print(h, seen)
print('{host}', ask('{host}', {port}))
"#,
        port = keeper.rsplit(':').next().unwrap()
    );
    let probe_pod = format!(
        "apiVersion: v1\nkind: Pod\nmetadata:\n  name: tenir-engine-probe\n  namespace: tenir-system\n  labels: {{ tenir.dev/engine-job: probe }}\nspec:\n  serviceAccountName: tenir-engine\n  automountServiceAccountToken: false\n  restartPolicy: Never\n  securityContext: {{ runAsNonRoot: true, runAsUser: 10001, seccompProfile: {{ type: RuntimeDefault }} }}\n  containers:\n    - name: probe\n      image: {probe}\n      securityContext: {{ allowPrivilegeEscalation: false, capabilities: {{ drop: [ALL] }} }}\n      command: [python3, -c, {program:?}]\n"
    );
    k(
        &[
            "-n",
            "tenir-system",
            "delete",
            "pod",
            "tenir-engine-probe",
            "--ignore-not-found",
        ],
        None,
    );
    k(&apply, Some(probe_pod.as_bytes()));
    let mut seen = String::new();
    for _ in 0..60 {
        let phase = k(
            &[
                "-n",
                "tenir-system",
                "get",
                "pod",
                "tenir-engine-probe",
                "-o",
                "jsonpath={.status.phase}",
            ],
            None,
        );
        if phase == "Succeeded" || phase == "Failed" {
            seen = k(&["-n", "tenir-system", "logs", "tenir-engine-probe"], None);
            break;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    println!("{seen}");
    assert!(seen.contains("kubernetes.default.svc closed"), "{seen}");
    assert!(seen.contains("ax-server.ax-system.svc closed"), "{seen}");
    assert!(seen.contains(&format!("{host} open")), "{seen}");
    k(
        &["-n", "tenir-system", "delete", "pod", "tenir-engine-probe"],
        None,
    );

    // A job, in its own pod: its answer arrives and is validated.
    let writer = Writer::from_kubeconfig(
        std::path::Path::new(&kubeconfig),
        Some(&context),
        Scope::tenir(),
    )
    .await
    .unwrap();
    let engine = ClusterEngine {
        writer,
        pending,
        namespace: "tenir-system".into(),
        image,
        keeper,
        model_secret: "tenir-engine-model".into(),
    };
    let planted = planted();
    let job = Job::Explain(ExplainInput {
        workload: "growth/echo".into(),
        failed_checks: vec!["it exited with 3".into()],
        task_state: vec![format!("log: export GITHUB_TOKEN={planted}")],
        platform_state: Vec::new(),
        recent_changes: Vec::new(),
        diagnosis: None,
    });
    let limits = Limits {
        time: Duration::from_secs(120),
        ..Limits::default()
    };
    let output = engine.run(&job, limits).await;
    let Ok(Some(Output::Explain(explanation))) = output else {
        panic!("{output:?}");
    };
    assert_eq!(explanation.cause, "The agent stops with 3.");
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2, "the tool call, then the answer");
    assert!(
        requests.iter().all(|r| !r.to_string().contains(&planted)),
        "the secret reached the model"
    );
    k(
        &[
            "-n",
            "tenir-system",
            "delete",
            "secret",
            "tenir-engine-model",
        ],
        None,
    );
}
