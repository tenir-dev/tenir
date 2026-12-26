// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

pub mod accept;
pub mod agent;
pub mod agent_proof;
pub mod agent_trial;
pub mod apply;
pub mod console;
pub mod copy_images;
pub mod decide;
pub mod declare;
pub mod engine_job;
pub mod ensure_secret;
pub mod exit;
pub mod follows;
pub mod for_models;
pub mod forward;
pub mod held_images;
pub mod init;
pub mod install;
pub mod keeper;
pub mod key_relay;
pub mod known;
pub mod login;
pub mod model_fetch;
pub mod model_proof;
pub mod old_flags;
pub mod on;
pub mod onboard;
pub mod person;
pub mod pin;
pub mod preflight;
pub mod reach;
pub mod registry_secrets;
pub mod render;
pub mod restart;
pub mod retire;
pub mod run;
pub mod run_driver;
pub mod sample_image;
pub mod service_proof;
pub mod session_driver;
pub mod slack;
pub mod snapshot_storage;
pub mod starts;
pub mod status;
pub mod verify;
pub mod wrap;

use tenir_packs::Index;

/// The packs built into this binary.
pub fn packs() -> anyhow::Result<Index> {
    Index::builtin().map_err(|errors| {
        let lines: Vec<String> = errors.iter().map(ToString::to_string).collect();
        anyhow::anyhow!("the packs in this build are invalid: {}", lines.join("; "))
    })
}

/// Whether `charter` allows models, in a build that serves them.
pub fn serves_models(charter: &tenir_record::charter::Charter) -> bool {
    use tenir_packs::needs::{KSERVE, Needs};
    Needs::of(charter.may_run.iter().map(|m| m.kind)).contains(KSERVE)
}

/// A digest cut to its first twelve hex digits; any other version as it is.
pub fn short_version(version: &str) -> String {
    match version.strip_prefix("sha256:") {
        Some(hex) if hex.len() > 12 => format!("sha256:{}…", &hex[..12]),
        _ => version.to_owned(),
    }
}

/// Resolves when a command that runs until it is stopped is asked to stop:
/// with SIGTERM, as Kubernetes asks a pod it replaces, or with ctrl-c. In
/// a container the command is the first process, which hears no SIGTERM
/// without a handler of its own: so the handler is set when this is
/// called, before anything waits on it.
pub fn stopped() -> impl std::future::Future<Output = ()> {
    #[cfg(unix)]
    let term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate());
    async move {
        #[cfg(unix)]
        match term {
            Ok(mut term) => {
                tokio::select! {
                    _ = term.recv() => {}
                    _ = tokio::signal::ctrl_c() => {}
                }
                return;
            }
            Err(e) => eprintln!("tenir: listening for SIGTERM: {e}"),
        }
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[cfg(test)]
mod tests {
    /// SIGTERM, which Kubernetes sends a pod it replaces, stops the keeper,
    /// the console and the agent; the keeper then gives its lease back. The
    /// handler is set before the signal comes, so the test process is not
    /// ended by it.
    #[cfg(unix)]
    #[tokio::test]
    async fn sigterm_stops_a_command_that_runs_until_stopped() {
        let stop = super::stopped();
        let sent = std::process::Command::new("kill")
            .args(["-TERM", &std::process::id().to_string()])
            .status()
            .unwrap();
        assert!(sent.success());
        tokio::time::timeout(std::time::Duration::from_secs(10), stop)
            .await
            .expect("SIGTERM stops it");
    }
}
