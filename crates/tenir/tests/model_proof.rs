// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir model-proof` as its Job runs it: the arguments, how it stops, and
//! what it leaves for the keeper. Nothing is sent: no load generator is there.

use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use tenir_keeper::model::proof::{Failed, Kind, Said};
use tenir_packs::render::model_proof::{DOOR_CA, PROOF_COMMAND, TOKEN_FILE};

const TOKEN: &str = "a-token-that-no-line-shows";
const PLAN: &str = r#"{
  "of": "sha256:0", "number": 1, "model": "answers", "maxModelLen": 4096, "alone": "chat",
  "classes": [{
    "name": "chat",
    "traffic": {
      "shape": { "prompt": 100, "output": 10 },
      "slo": { "ttft": "1s", "tpot": "50ms", "goodput": "99%" }
    },
    "stages": [{ "requests": 100, "seconds": 60, "within": 10,"flight": 100, "tokens": 10000 }]
  }]
}"#;

/// The command, in a folder in place of those that its Job mounts.
fn proof(folder: &Path, plan: &str) -> Command {
    for one in ["work", "token"] {
        std::fs::create_dir(folder.join(one)).unwrap();
    }
    std::fs::write(folder.join("token").join(TOKEN_FILE), TOKEN).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_tenir"));
    command
        .args([PROOF_COMMAND, "--version", "growth/answers@5e4673b0"])
        .args(["--plan", plan])
        .arg("--work")
        .arg(folder.join("work"))
        .arg("--token")
        .arg(folder.join("token"))
        .env(DOOR_CA, "-----BEGIN CERTIFICATE-----")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

/// Why it failed, from its last line, and the status it ended with.
fn failed(out: &Output) -> (Failed, Option<i32>) {
    let log = String::from_utf8(out.stdout.clone()).unwrap();
    let last = log.lines().last().unwrap_or_default();
    let Some(Said::Failed(failed)) = Said::read(last) else {
        panic!("{log}");
    };
    let errors = String::from_utf8_lossy(&out.stderr);
    assert!(errors.is_empty(), "{errors}");
    assert!(!log.contains(TOKEN), "{log}");
    (failed, out.status.code())
}

#[test]
fn a_plan_that_cannot_be_read_says_nothing_of_the_model() {
    let folder = tempfile::tempdir().unwrap();
    let out = proof(folder.path(), "{}").output().unwrap();
    let (failed, status) = failed(&out);
    assert_eq!((failed.kind, status), (Kind::Arguments, Some(75)));
}

/// It writes what the load generator sends, and waits for it. Kubernetes sends
/// SIGTERM when a node is drained, which is no result.
#[test]
fn a_proof_that_is_told_to_stop_has_no_result() {
    let folder = tempfile::tempdir().unwrap();
    let child = proof(folder.path(), PLAN).spawn().unwrap();
    let go = folder.path().join("work/1/_go");
    let began = Instant::now();
    while !go.exists() {
        assert!(began.elapsed() < Duration::from_secs(60), "no stage");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(folder.path().join("work/1/chat.json").exists());
    let id = child.id().to_string();
    assert!(
        Command::new("kill")
            .args(["-TERM", &id])
            .status()
            .unwrap()
            .success()
    );
    let (failed, status) = failed(&child.wait_with_output().unwrap());
    assert_eq!((failed.kind, status), (Kind::Stopped, Some(143)));
}
