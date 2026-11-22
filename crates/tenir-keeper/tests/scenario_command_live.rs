// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A scenario's command check, in the cluster: a run with `debug: true`,
//! driven from a pod with the keeper's account and pod certificate, then a
//! command in the sandbox through Agent Substrate's router. One check finds
//! the file that the agent wrote and passes, the other fails.
//!
//! `TENIR_TEST_KUBECONFIG` and `TENIR_TEST_CONTEXT` name the cluster, and
//! `TENIR_TEST_TENIR_IMAGE` the Tenir image the pod runs. The router must
//! allow the keeper's identity, as the agent-substrate pack sets it up.

use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

fn kubectl(kubeconfig: &str, context: &str, args: &[&str], stdin: Option<&[u8]>) -> (bool, String) {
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
    let text = if out.status.success() {
        String::from_utf8_lossy(&out.stdout).into_owned()
    } else {
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    (out.status.success(), text)
}

fn job(name: &str, image: &str, check: &[&str]) -> serde_json::Value {
    let template = serde_json::json!({
        "atespace": "default",
        "name": name,
        "image": "",
        "command": ["sh", "-c", "echo '## Notes' > /tmp/NOTES.md; echo wrote the notes"],
        "debug": true,
        "cpu": "250m",
        "memory": "256Mi",
    });
    serde_json::json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": { "name": name, "namespace": "tenir-system" },
        "spec": {
            "backoffLimit": 0,
            "ttlSecondsAfterFinished": 600,
            "template": {
              "metadata": { "labels": { "tenir.dev/ax-client": "true" } },
              "spec": {
                "serviceAccountName": "tenir-keeper",
                "restartPolicy": "Never",
                "securityContext": {
                    "runAsNonRoot": true,
                    "runAsUser": 10001,
                    "seccompProfile": { "type": "RuntimeDefault" },
                },
                "containers": [{
                    "name": "run",
                    "image": image,
                    "args": [
                        "run-driver", "--workload", "default/check-test", "--deadline", "3m",
                        "--task-json", template.to_string(),
                        "--check-command-json", serde_json::to_string(check).unwrap(),
                    ],
                    "securityContext": {
                        "allowPrivilegeEscalation": false,
                        "readOnlyRootFilesystem": true,
                        "capabilities": { "drop": ["ALL"] },
                    },
                    "volumeMounts": [
                        { "name": "podidentity", "mountPath": "/run/podidentity.podcert.ate.dev", "readOnly": true },
                        { "name": "servicedns-ca", "mountPath": "/run/servicedns-ca", "readOnly": true },
                    ],
                }],
                "volumes": [
                    { "name": "podidentity", "projected": { "sources": [{ "podCertificate": {
                        "signerName": "podidentity.podcert.ate.dev/identity",
                        "keyType": "ECDSAP256",
                        "credentialBundlePath": "credential-bundle.pem",
                    } }] } },
                    { "name": "servicedns-ca", "projected": { "sources": [{ "clusterTrustBundle": {
                        "signerName": "servicedns.podcert.ate.dev/identity",
                        "labelSelector": { "matchLabels": { "podcert.ate.dev/canarying": "live" } },
                        "path": "trust-bundle.pem",
                    } }] } },
                ],
            } },
        },
    })
}

#[ignore = "live: suite/live.sh runs it against the suite's cluster"]
#[tokio::test]
async fn a_command_check_through_the_router_passes_and_fails() {
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let (Some(kubeconfig), Some(context), Some(image)) = (
        var("TENIR_TEST_KUBECONFIG"),
        var("TENIR_TEST_CONTEXT"),
        var("TENIR_TEST_TENIR_IMAGE"),
    ) else {
        panic!("TENIR_TEST_KUBECONFIG, _CONTEXT or _TENIR_IMAGE is not set: suite/live.sh sets it");
    };
    let k = |args: &[&str], stdin: Option<&[u8]>| kubectl(&kubeconfig, &context, args, stdin);
    // The keeper reads the run's lines from the pool's workers, as the
    // worker-pool pack lets it.
    let access = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(
        "../../fixtures/records/trees/built/platform/lab/system/tenir-workers/trial-access.yaml",
    );
    let (ok, text) = k(
        &[
            "apply",
            "--server-side",
            "--force-conflicts",
            "-f",
            access.to_str().unwrap(),
        ],
        None,
    );
    assert!(ok, "{text}");

    let cases = [
        (
            "tenir-check-test-finds",
            vec!["test", "-s", "/tmp/NOTES.md"],
            0,
        ),
        (
            "tenir-check-test-misses",
            vec!["test", "-s", "/tmp/MISSING.md"],
            1,
        ),
    ];
    for (name, _, _) in &cases {
        let _ = k(
            &[
                "-n",
                "tenir-system",
                "delete",
                "job",
                name,
                "--ignore-not-found",
                "--wait",
            ],
            None,
        );
    }
    for (name, check, want) in &cases {
        let body = job(name, &image, check).to_string();
        let (ok, text) = k(&["apply", "-f", "-"], Some(body.as_bytes()));
        assert!(ok, "{text}");
        let mut done = String::new();
        for _ in 0..120 {
            let (_, state) = k(
                &[
                    "-n",
                    "tenir-system",
                    "get",
                    "job",
                    name,
                    "-o",
                    "jsonpath={.status.succeeded}/{.status.failed}",
                ],
                None,
            );
            if state != "/" && !state.is_empty() {
                done = state;
                break;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        let (_, logs) = k(
            &["-n", "tenir-system", "logs", &format!("job/{name}")],
            None,
        );
        eprintln!("{name} ({done}):\n{logs}");
        let check_line = logs
            .lines()
            .rev()
            .find_map(|l| {
                serde_json::from_str::<serde_json::Value>(l)
                    .ok()
                    .filter(|v| v.get("check").is_some())
            })
            .unwrap_or_else(|| panic!("{name} printed no check: {logs}"));
        assert_eq!(
            check_line
                .pointer("/check/exitCode")
                .and_then(serde_json::Value::as_i64),
            Some(*want),
            "{} for {check:?}: {check_line}",
            name
        );
        let succeeded = done.starts_with('1');
        assert_eq!(succeeded, *want == 0, "{name}: {done}");
    }
    for (name, _, _) in &cases {
        let _ = k(
            &[
                "-n",
                "tenir-system",
                "delete",
                "job",
                name,
                "--ignore-not-found",
            ],
            None,
        );
    }
}
