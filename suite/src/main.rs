// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Tenir's suite: scenarios against the kind cluster that
//! `suite/cluster/up.sh` made. `suite/run.sh` runs it.

mod browser;
mod cluster;
mod images;
mod keeper;
mod logs;
mod packs;
mod record;
mod scenarios;
mod standin;
mod standin_github;

use std::process::ExitCode;

use cluster::Cluster;

#[tokio::main]
async fn main() -> ExitCode {
    // adk-rust's HTTP client brings a second TLS crypto provider, so the
    // process names its own.
    let _ = rustls::crypto::ring::default_provider().install_default();
    if std::env::args().nth(1).as_deref() == Some("--list") {
        for name in scenarios::ALL {
            println!("{name}");
        }
        return ExitCode::SUCCESS;
    }
    // `--check-logs <dir>`: logs are kept only when the secret filter would
    // find nothing in them.
    if std::env::args().nth(1).as_deref() == Some("--check-logs") {
        let Some(dir) = std::env::args().nth(2) else {
            eprintln!("usage: tenir-suite --check-logs <dir>");
            return ExitCode::from(2);
        };
        return match logs::check(std::path::Path::new(&dir)) {
            Ok(findings) if findings.is_empty() => {
                println!("no secret in the logs under {dir}");
                ExitCode::SUCCESS
            }
            Ok(findings) => {
                for found in &findings {
                    println!("SECRET {}: {}", found.file.display(), found.rule);
                }
                ExitCode::FAILURE
            }
            Err(e) => {
                eprintln!("{e:#}");
                ExitCode::from(2)
            }
        };
    }
    let cluster = match Cluster::from_env() {
        Ok(cluster) => cluster,
        Err(e) => {
            eprintln!("{e:#}");
            return ExitCode::from(2);
        }
    };
    let named: Vec<String> = std::env::args().skip(1).collect();
    let chosen: Vec<&str> = if named.is_empty() {
        scenarios::ALL.to_vec()
    } else {
        named.iter().map(String::as_str).collect()
    };
    let mut failed = Vec::new();
    for name in chosen {
        println!("== {name}");
        match scenarios::run(name, &cluster).await {
            Ok(()) => println!("PASS {name}"),
            Err(e) => {
                println!("FAIL {name}: {e:#}");
                failed.push(name);
            }
        }
    }
    if failed.is_empty() {
        ExitCode::SUCCESS
    } else {
        println!("failed: {}", failed.join(", "));
        ExitCode::FAILURE
    }
}
