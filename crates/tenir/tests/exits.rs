// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a command's exit status says is the same on every command, and the
//! CLI reference says it in one table: this holds the commands to it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The rows of the tables under "Exit statuses" in the CLI reference, each
/// as its cells.
fn tables() -> Vec<Vec<String>> {
    let text = std::fs::read_to_string(root().join("docs/reference/cli.md")).unwrap();
    let (_, section) = text
        .split_once("\n## Exit statuses\n")
        .expect("the section");
    let section = section.split("\n## ").next().unwrap();
    section
        .lines()
        .filter(|line| line.starts_with("| `"))
        .map(|line| {
            line.trim_matches('|')
                .split('|')
                .map(|cell| cell.trim().to_owned())
                .collect()
        })
        .collect()
}

fn named(cell: &str) -> Vec<String> {
    cell.split(", ")
        .map(|name| name.trim_matches('`').to_owned())
        .collect()
}

/// The statuses of the reference, and for each command that gives 2 or 66,
/// those that it gives beside 0, 1 and 64.
fn reference() -> (BTreeSet<i32>, BTreeMap<String, BTreeSet<i32>>) {
    let mut statuses = BTreeSet::new();
    let mut commands = BTreeMap::new();
    for row in tables() {
        if let Ok(status) = named(&row[0])[0].parse() {
            statuses.insert(status);
            continue;
        }
        let more: BTreeSet<i32> = [(2, 2), (3, 66)]
            .into_iter()
            .filter(|(cell, _)| row.get(*cell).is_some_and(|text| !text.is_empty()))
            .map(|(_, status)| status)
            .collect();
        for command in named(&row[0]) {
            commands.insert(command, more.clone());
        }
    }
    (statuses, commands)
}

fn tenir(home: &Path, line: &str) -> (i32, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_tenir"))
        .args(line.split(' '))
        .current_dir(home)
        .env("TENIR_HOME", home)
        .env("KUBECONFIG", home.join("no-kubeconfig"))
        .env("DOCKER_CONFIG", home)
        .env_remove("TENIR_RECORD_REPOSITORY")
        .env_remove("TENIR_KEEPER")
        .env_remove("TENIR_GITHUB_TOKEN")
        .env_remove("TENIR_GITHUB_CLIENT_ID")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    (out.status.code().expect("a status"), said)
}

/// The commands that `tenir --help` lists.
fn commands() -> Vec<String> {
    let out = Command::new(env!("CARGO_BIN_EXE_tenir"))
        .arg("--help")
        .output()
        .unwrap();
    let help = String::from_utf8(out.stdout).unwrap();
    let commands: Vec<String> = help
        .lines()
        .filter_map(|line| line.strip_prefix("  "))
        .filter(|line| line.starts_with(|c: char| c.is_ascii_lowercase()))
        .filter_map(|line| line.split_once("  "))
        .map(|(command, _)| command.to_owned())
        .collect();
    assert!(commands.len() > 20, "{help}");
    commands
}

/// A command line of each command that fails, with nothing it needs there,
/// and nothing that a person could do for it to go on.
const FAILS: &[(&str, &str)] = &[
    ("onboard", "onboard --cluster lab --stop-after nowhere"),
    ("login", "login"),
    ("whoami", "whoami"),
    ("use", "use lab"),
    ("logout", "logout --cluster lab"),
    (
        "declare",
        "declare ghcr.io/acme/echo:1 --team growth --record acme/record --as alice",
    ),
    ("accept", "accept growth/echo --dir nowhere --as alice"),
    (
        "decide",
        "decide some-decision yes --dir nowhere --as alice",
    ),
    ("retire", "retire growth/echo --dir nowhere --as alice"),
    ("hold", "hold --cluster lab --dir nowhere --as avery"),
    ("release", "release --cluster lab --dir nowhere --as avery"),
    ("pin", "pin ax 1.4 --cluster lab --dir nowhere --as avery"),
    ("status", "status --keeper http://127.0.0.1:9"),
    ("run", "run growth/echo --keeper http://127.0.0.1:9"),
    ("runs", "runs growth/echo --keeper http://127.0.0.1:9"),
    ("init", "init --cluster Lab --ops avery"),
    (
        "install",
        "install --cluster lab --record acme/record --charter nowhere",
    ),
    ("render", "render --cluster lab --dir nowhere"),
    ("preflight", "preflight --database-volume-size lots"),
    ("follows", "follows --dir nowhere --at-least 0.9.0 main"),
    ("starts", "starts --dir nowhere main"),
    (
        "copy-images",
        "copy-images --to registry.example.com/acme --charter nowhere",
    ),
];

/// And of those that judge, one that finds nothing to judge.
const UNREAD: &[(&str, &str)] = &[
    (
        "verify",
        "verify --dir nowhere --base a --head b --actor alice",
    ),
    ("preflight", "preflight --observations nowhere"),
    (
        "check-wrap",
        "check-wrap 127.0.0.1:9/a/b@sha256:0000 --original 127.0.0.1:9/a/c:1 --runner 127.0.0.1:9/a/r:1",
    ),
];

#[test]
fn a_status_says_the_same_on_every_command() {
    let home = tempfile::tempdir().unwrap();
    let (statuses, special) = reference();
    assert_eq!(statuses, [0, 1, 2, 64, 66].into(), "the reference's table");
    let known = commands();
    for command in special.keys() {
        assert!(
            known.contains(command) || command == "check-wrap",
            "{command} of the reference is a command: {known:?}"
        );
    }
    for command in &known {
        let (status, said) = tenir(home.path(), &format!("{command} --no-such-flag"));
        assert_eq!(status, 64, "{command}: {said}");
    }
    for (command, line) in FAILS {
        let (status, said) = tenir(home.path(), line);
        assert_eq!(status, 1, "{command}: {said}");
        assert!(said.starts_with("tenir: "), "{command}: {said}");
    }
    for (command, line) in UNREAD {
        let (status, said) = tenir(home.path(), line);
        assert_eq!(status, 66, "{command}: {said}");
        assert!(
            special[*command].contains(&66),
            "the reference says that {command} gives 66"
        );
    }
    let unread: BTreeSet<&str> = UNREAD.iter().map(|(command, _)| *command).collect();
    for (command, gives) in &special {
        assert_eq!(
            gives.contains(&66),
            unread.contains(command.as_str()),
            "{command}"
        );
    }
    // Every command that a person types has a line here, or runs in the
    // cluster until it is stopped.
    let until_stopped = ["keeper", "agent", "slack", "console"];
    let in_a_job = ["wrap", "stage", "help"];
    for command in &known {
        assert!(
            FAILS.iter().chain(UNREAD).any(|(c, _)| c == command)
                || until_stopped.contains(&command.as_str())
                || in_a_job.contains(&command.as_str()),
            "{command} has a line that fails"
        );
    }
}

/// What gives 2 is a wait on a person: `clusters.rs`, `local.rs` and
/// `onboard.rs` show each of them. The reference names the same commands.
#[test]
fn the_commands_that_wait_are_the_reference_s() {
    let (_, special) = reference();
    let waits: Vec<&str> = special
        .iter()
        .filter(|(_, gives)| gives.contains(&2))
        .map(|(command, _)| command.as_str())
        .collect();
    assert_eq!(
        waits,
        [
            "accept", "decide", "hold", "onboard", "pin", "release", "retire"
        ]
    );
}
