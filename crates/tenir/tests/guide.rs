// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The guide that `tenir onboard guide` prints names only what exists: every
//! `tenir …` command in its code runs with `--help`, and every flag it names
//! is in that command's help, so an agent that follows it never meets a
//! command or a flag that this release does not have.

use std::process::{Command, Output};

const GUIDE: &str = include_str!("../assets/onboard/guide.md");

fn tenir(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tenir"))
        .args(args)
        .output()
        .expect("tenir runs")
}

/// The text in the guide's code: each `…` span, and each line of a fenced
/// block.
fn code() -> Vec<String> {
    let mut found = Vec::new();
    let mut fenced = false;
    for line in GUIDE.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            found.push(line.trim().to_owned());
            continue;
        }
        let mut spans = line.split('`');
        spans.next();
        while let Some(span) = spans.next() {
            found.push(span.to_owned());
            spans.next();
        }
    }
    found
}

/// A command the guide names: its words after `tenir`, up to the first that
/// is not a subcommand's name, and the flags it passes.
struct Named {
    words: Vec<String>,
    flags: Vec<String>,
}

/// Every `tenir …` command in the guide's code, and every flag that its code
/// names alone, which belongs to `tenir onboard`.
fn named() -> Vec<Named> {
    let mut all = Vec::new();
    let mut alone = Vec::new();
    for text in code() {
        let mut tokens = text.split_whitespace();
        let first = tokens.next().unwrap_or_default();
        if first == "tenir" {
            let mut words = Vec::new();
            let mut flags = Vec::new();
            let mut subcommand = true;
            for token in tokens {
                if let Some(flag) = token.strip_prefix("--") {
                    flags.push(flag.split('=').next().unwrap_or_default().to_owned());
                    subcommand = false;
                } else if subcommand && token.chars().all(|c| c.is_ascii_lowercase() || c == '-') {
                    words.push(token.to_owned());
                } else {
                    subcommand = false;
                }
            }
            all.push(Named { words, flags });
        } else if let Some(flag) = first.strip_prefix("--") {
            alone.push(flag.split('=').next().unwrap_or_default().to_owned());
        }
    }
    all.push(Named {
        words: vec!["onboard".to_owned()],
        flags: alone,
    });
    all
}

#[test]
fn the_guide_prints_as_compiled() {
    let out = tenir(&["onboard", "guide"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8(out.stdout).expect("UTF-8"), GUIDE);
}

#[test]
fn every_command_and_flag_the_guide_names_exists() {
    let named = named();
    assert!(
        named.iter().any(|n| n.words == ["onboard", "next"]),
        "the guide names `tenir onboard next`"
    );
    for Named { words, flags } in &named {
        let mut args: Vec<&str> = words.iter().map(String::as_str).collect();
        args.push("--help");
        let out = tenir(&args);
        let help = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "the guide names `tenir {}`, which does not run: {}",
            words.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
        for flag in flags {
            assert!(
                help.contains(&format!("--{flag}")),
                "the guide passes `--{flag}` to `tenir {}`, whose help does not name it",
                words.join(" ")
            );
        }
    }
}
