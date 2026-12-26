// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a person sees first: `tenir --help`, and `tenir` alone.

use std::process::Command;

/// What `tenir` prints on its standard output, given these arguments.
fn tenir(args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_tenir"))
        .args(args)
        .output()
        .expect("run tenir");
    assert!(out.status.success(), "tenir {args:?} failed");
    String::from_utf8(out.stdout).expect("utf-8 output")
}

#[test]
fn help_lists_the_commands_under_headings_and_says_where_to_start() {
    insta::assert_snapshot!("help", tenir(&["--help"]));
}

#[test]
fn without_a_command_it_prints_the_same_help() {
    assert_eq!(tenir(&[]), tenir(&["--help"]));
    assert_eq!(tenir(&["help"]), tenir(&["--help"]));
}

#[test]
fn a_command_s_help_ends_with_an_example() {
    let help = tenir(&["status", "--help"]);
    assert!(
        help.trim_end()
            .ends_with("Examples:\n  tenir status\n  tenir status --cluster lab\n  tenir status growth/notes-agent"),
        "{help}"
    );
}

/// Nothing serves a model yet: the command says so, and opens nothing.
#[test]
fn a_model_is_not_declared_until_models_are_ready() {
    for more in [&["--dry-run"][..], &["--traffic", "no-such-file.yaml"]] {
        let out = Command::new(env!("CARGO_BIN_EXE_tenir"))
            .args([
                "declare",
                "--model",
                "hf://Qwen/Qwen3-8B",
                "--team",
                "support",
            ])
            .args(more)
            .output()
            .expect("run tenir");
        assert!(!out.status.success());
        assert!(out.stdout.is_empty());
        let said = String::from_utf8(out.stderr).expect("utf-8 output");
        assert!(
            said.contains("does not serve models yet, so nothing was opened"),
            "{more:?}: {said}"
        );
    }
}
