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
mod psi;
mod record;
mod scenarios;
mod standin;
mod standin_github;
mod substrate;

use std::process::ExitCode;

use cluster::Cluster;

#[tokio::main]
async fn main() -> ExitCode {
    // adk-rust's HTTP client brings a second TLS crypto provider, so the
    // process names its own.
    // rustls 0.23.48 deprecates ring for its lack of post-quantum key exchange; Tenir keeps ring.
    #[allow(deprecated)]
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
                    println!("SECRET {found}");
                }
                ExitCode::FAILURE
            }
            Err(e) => {
                eprintln!("{e:#}");
                ExitCode::from(2)
            }
        };
    }
    // `--mask-traces <dir>`: masks in agent-first's traces what the secret
    // filter finds that is not a file's name, and every JSON Web Token's
    // shape, and says where, by file, line and rule.
    if std::env::args().nth(1).as_deref() == Some("--mask-traces") {
        let Some(dir) = std::env::args().nth(2) else {
            eprintln!("usage: tenir-suite --mask-traces <dir>");
            return ExitCode::from(2);
        };
        return match logs::mask(std::path::Path::new(&dir)) {
            Ok(masked) => {
                for file in &masked {
                    for (found, kind) in &file.findings {
                        let what = match kind {
                            logs::Kind::FileName => "KEPT, a file's name:",
                            logs::Kind::Value => "MASKED:",
                        };
                        println!("{what} {found}");
                    }
                    for line in &file.tokens {
                        println!(
                            "MASKED: {}:{line}: a JSON Web Token's shape, or the whole line",
                            file.file.display()
                        );
                    }
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{e:#}");
                ExitCode::from(2)
            }
        };
    }
    // `--check-traces <dir>`: agent-first's traces, after the scenario
    // masked what the filter finds there, are kept only when nothing is left
    // but a file's name. Every other caller uses `--check-logs`.
    if std::env::args().nth(1).as_deref() == Some("--check-traces") {
        let Some(dir) = std::env::args().nth(2) else {
            eprintln!("usage: tenir-suite --check-traces <dir>");
            return ExitCode::from(2);
        };
        return match logs::check_traces(std::path::Path::new(&dir)) {
            Ok(left) if left.is_empty() => {
                println!("no secret in the traces under {dir}");
                ExitCode::SUCCESS
            }
            Ok(left) => {
                for found in &left {
                    println!("SECRET {found}");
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
    let mut not_run = Vec::new();
    // Read once, when the first scenario that needs it comes.
    let mut pressure: Option<Option<String>> = None;
    for name in chosen {
        println!("== {name}");
        if psi::needed_by(name) {
            let missing = pressure.get_or_insert_with(|| match psi::read(&cluster) {
                Ok(nodes) => psi::missing(&nodes),
                Err(e) => {
                    println!(
                        "  whether the nodes count memory pressure could not be read, so it runs: {e:#}"
                    );
                    None
                }
            });
            if let Some(why) = missing {
                println!("NOT RUN {name}: {why}");
                not_run.push(name);
                continue;
            }
        }
        match scenarios::run(name, &cluster).await {
            Ok(()) => println!("PASS {name}"),
            Err(e) => {
                println!("FAIL {name}: {e:#}");
                failed.push(name);
            }
        }
    }
    if !failed.is_empty() {
        println!("failed: {}", failed.join(", "));
    }
    if let Some(Some(why)) = &pressure
        && !not_run.is_empty()
    {
        println!("not run: {}: {why}", not_run.join(", "));
    }
    ExitCode::from(status(failed.len(), not_run.len()))
}

/// The suite's exit status: 0 when every scenario named ran and passed, 1
/// when one failed, whatever else happened, and 3 when none failed but some
/// could not run on this machine. A run with scenarios not run is not a full
/// pass, so a script that checks the status must not take it for one; it is
/// no failure either, and the last line says what this machine lacks. 2 is
/// the suite not starting at all.
fn status(failed: usize, not_run: usize) -> u8 {
    if failed > 0 {
        1
    } else if not_run > 0 {
        3
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::status;

    #[test]
    fn a_run_with_scenarios_not_run_is_neither_a_pass_nor_a_failure() {
        assert_eq!(status(0, 0), 0);
        assert_eq!(status(0, 2), 3);
        assert_eq!(status(1, 0), 1);
        // A failure is the news, whatever did not run beside it.
        assert_eq!(status(1, 2), 1);
    }
}
