// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir model-fetch` as its Job runs it: the arguments, how it stops, and
//! what it leaves for the keeper. No test reaches the hub.

use std::io::Read as _;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use tenir_keeper::model::fetch::{Failed, Kind};
use tenir_packs::render::model::FETCH_DONE;
use tenir_packs::render::model_fetch::FETCH_COMMAND;

const SOURCE: &str = "hf://acme/tiny:9c925d64d72725edaf899c6cb9c377fd0709d9c5";
const FOLDER: &str = "9c925d64d727";
const TOKEN: &str = "a-token-that-no-line-shows";

/// The command, with a proxy of this machine between it and any hub.
fn fetch(volume: &Path, source: &str, proxy: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tenir"));
    command
        .args([FETCH_COMMAND, "--source", source])
        .arg("--into")
        .arg(volume.join(FOLDER))
        .args(["--keep", "0123456789ab", "--keep", FOLDER])
        .arg("--volume")
        .arg(volume)
        .env("HF_TOKEN", TOKEN)
        .env("HTTPS_PROXY", proxy)
        .env_remove("NO_PROXY")
        .env_remove("no_proxy");
    command
}

/// Why it failed, from its last line, and the status it ended with.
fn failed(out: &Output) -> (Failed, Option<i32>) {
    let log = String::from_utf8(out.stdout.clone()).unwrap();
    let last = log.lines().last().unwrap_or_default();
    let failed = Failed::read(last).unwrap_or_else(|| panic!("{log}"));
    let errors = String::from_utf8_lossy(&out.stderr);
    assert!(errors.is_empty(), "{errors}");
    assert!(!log.contains(TOKEN), "{log}");
    (failed, out.status.code())
}

#[test]
fn a_source_it_cannot_fetch_is_refused_and_not_tried_again() {
    let volume = tempfile::tempdir().unwrap();
    let out = fetch(volume.path(), "s3://acme/tiny", "http://127.0.0.1:9").output();
    let (failed, status) = failed(&out.unwrap());
    assert_eq!((failed.kind, status), (Kind::Source, Some(78)));
}

#[test]
fn files_that_are_there_are_not_fetched_again() {
    let volume = tempfile::tempdir().unwrap();
    let folder = volume.path().join(FOLDER);
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join(FETCH_DONE), "").unwrap();
    let out = fetch(volume.path(), SOURCE, "http://127.0.0.1:9").output();
    let out = out.unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("already"));
}

/// Kubernetes sends SIGTERM when a node is drained. The Job must not count
/// that as the end of the fetch.
#[test]
fn a_fetch_that_is_told_to_stop_ends_and_is_tried_again() {
    let volume = tempfile::tempdir().unwrap();
    // It takes the connection and never answers.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = format!("http://{}", silent.local_addr().unwrap());
    let child = fetch(volume.path(), SOURCE, &proxy)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (mut asked, _) = silent.accept().unwrap();
    let mut first = [0; 7];
    asked.read_exact(&mut first).unwrap();
    assert_eq!(&first, b"CONNECT");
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
