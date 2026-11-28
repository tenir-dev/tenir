// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The programs `discover` runs, `docker` and `gh`, each with a time limit.
//! Only the reads listed in [`Read`] can be run from here, so a probe cannot
//! change the machine through a program, not even by a mistake added later.

use std::time::Duration;

/// A program's read, by what it reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Read {
    /// `docker context ls`: the Docker contexts and which is current.
    DockerContexts,
    /// `docker info`: the daemon's version, memory, CPUs, kernel and
    /// architecture, through a context or the current one.
    DockerInfo { context: Option<String> },
    /// `docker ps -a`, every container, through a context or the current one.
    DockerContainers { context: Option<String> },
    /// `gh --version`.
    GhVersion,
    /// `gh auth token`: the token `gh` signs in to github.com with. It is
    /// kept in memory, sent to GitHub's API alone, and never printed.
    GhToken,
}

impl Read {
    fn program(&self) -> &'static str {
        match self {
            Self::DockerContexts | Self::DockerInfo { .. } | Self::DockerContainers { .. } => {
                "docker"
            }
            Self::GhVersion | Self::GhToken => "gh",
        }
    }

    fn args(&self) -> Vec<String> {
        let context = |context: &Option<String>| match context {
            Some(name) => vec!["--context".to_owned(), name.clone()],
            None => Vec::new(),
        };
        let words = |words: &[&str]| words.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
        match self {
            Self::DockerContexts => words(&["context", "ls", "--format", "{{json .}}"]),
            Self::DockerInfo { context: c } => {
                let mut args = context(c);
                args.extend(words(&["info", "--format", "{{json .}}"]));
                args
            }
            Self::DockerContainers { context: c } => {
                let mut args = context(c);
                args.extend(words(&["ps", "-a", "--no-trunc", "--format", "{{json .}}"]));
                args
            }
            Self::GhVersion => words(&["--version"]),
            Self::GhToken => words(&["auth", "token", "--hostname", "github.com"]),
        }
    }

    /// The command line as the person would type it, without the format.
    pub fn shown(&self) -> String {
        let mut line = self.program().to_owned();
        for arg in self.args() {
            if arg == "--format" || arg.starts_with("{{") {
                continue;
            }
            line.push(' ');
            line.push_str(&arg);
        }
        line
    }
}

/// What a program printed and how it ended.
#[derive(Debug, Clone)]
pub struct Output {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    /// The first line of what it printed on its standard error.
    pub fn first_error_line(&self) -> String {
        self.stderr
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("it printed nothing")
            .to_owned()
    }
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum Error {
    #[error("{0} is not installed, or not on the PATH")]
    NotInstalled(&'static str),
    #[error("{command} did not answer within {} s", .after.as_secs())]
    TimedOut { command: String, after: Duration },
    #[error("{command} could not be run: {reason}")]
    Failed { command: String, reason: String },
}

/// Runs a read, with no input, and stops it after `limit`.
pub async fn run(read: &Read, limit: Duration) -> Result<Output, Error> {
    let program = read.program();
    let mut command = tokio::process::Command::new(program);
    if program == "gh" {
        // No prompt, and no check for a newer gh, which writes its own state.
        command
            .env("GH_PROMPT_DISABLED", "1")
            .env("GH_NO_UPDATE_NOTIFIER", "1");
    }
    command
        .args(read.args())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let child = match command.spawn() {
        Ok(child) => child,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(Error::NotInstalled(program));
        }
        Err(e) => {
            return Err(Error::Failed {
                command: read.shown(),
                reason: e.to_string(),
            });
        }
    };
    match tokio::time::timeout(limit, child.wait_with_output()).await {
        Err(_) => Err(Error::TimedOut {
            command: read.shown(),
            after: limit,
        }),
        Ok(Err(e)) => Err(Error::Failed {
            command: read.shown(),
            reason: e.to_string(),
        }),
        Ok(Ok(output)) => Ok(Output {
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_read_is_a_read() {
        let reads = [
            Read::DockerContexts,
            Read::DockerInfo { context: None },
            Read::DockerInfo {
                context: Some("rancher-desktop".into()),
            },
            Read::DockerContainers { context: None },
            Read::GhVersion,
            Read::GhToken,
        ];
        let lines: Vec<String> = reads.iter().map(Read::shown).collect();
        assert_eq!(
            lines,
            [
                "docker context ls",
                "docker info",
                "docker --context rancher-desktop info",
                "docker ps -a --no-trunc",
                "gh --version",
                "gh auth token --hostname github.com",
            ]
        );
    }
}
