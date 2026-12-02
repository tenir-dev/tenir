// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The programs onboarding runs, `docker` and `gh`, each with a time
//! limit. A probe can run only the reads listed in [`Read`], so `discover`
//! cannot change the machine through a program, not even by a mistake added
//! later. A step runs the changes listed in [`Change`], and nothing else.
//! A key that a program needs is the file itself on its standard input, so
//! it never passes through Tenir.

use std::path::PathBuf;
use std::time::Duration;

/// A program's read, by what it reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Read {
    /// `docker context ls`: the Docker contexts and which is current.
    DockerContexts,
    /// `docker info`: the daemon's version, memory, CPUs, kernel and
    /// architecture, through a context or the current one.
    DockerInfo { context: Option<String> },
    /// `docker context inspect`: where a context, or the current one,
    /// reaches the daemon, for a push with a configuration of Tenir's.
    DockerHost { context: Option<String> },
    /// `gh --version`.
    GhVersion,
    /// `gh auth token`: the token `gh` signs in to github.com with. It is
    /// kept in memory, sent to GitHub's API alone, and never printed.
    GhToken,
}

/// A change a step makes to the machine, by what it changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// The person's browser at an address: `open` on macOS, `xdg-open` elsewhere.
    Open { url: String },
    /// `gh secret set` of an environment's secret, from a file that is
    /// `gh`'s standard input; `gh` seals it for the environment's key.
    EnvironmentSecret {
        repository: String,
        environment: String,
        name: String,
        from: PathBuf,
    },
    /// `gh secret set` of a repository's secret, from a file that is `gh`'s
    /// standard input; `gh` seals it for the repository's key.
    RepositorySecret {
        repository: String,
        name: String,
        from: PathBuf,
    },
    /// `docker build` of an image for a platform, such as `linux/amd64`, from
    /// a folder that holds its build file.
    BuildFolder {
        context: Option<String>,
        platform: String,
        tag: String,
        folder: PathBuf,
    },
    /// `docker push` of an image to its registry. With `config`, the
    /// folder of a Docker configuration that holds the registry's push
    /// credentials alone, as `DOCKER_CONFIG`, and the daemon reached at
    /// `host`, as `DOCKER_HOST`, since the person's contexts live in their
    /// own configuration.
    Push {
        context: Option<String>,
        tag: String,
        config: Option<PathBuf>,
        host: Option<String>,
    },
}

/// One program to run: its name or path, its arguments, its environment
/// beside ours, and what it reads on its standard input.
struct Invocation {
    program: PathBuf,
    args: Vec<String>,
    env: Vec<(String, String)>,
    stdin: Option<Input>,
}

/// What a program reads on its standard input.
enum Input {
    /// A file, opened for the program, whose contents never pass through
    /// Tenir.
    File(PathBuf),
}

/// `gh`, with no prompt, and no check for a newer gh, which writes its own
/// state.
fn gh(args: Vec<String>) -> Invocation {
    Invocation {
        program: PathBuf::from("gh"),
        args,
        env: vec![
            ("GH_PROMPT_DISABLED".to_owned(), "1".to_owned()),
            ("GH_NO_UPDATE_NOTIFIER".to_owned(), "1".to_owned()),
        ],
        stdin: None,
    }
}

fn words(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| (*w).to_owned()).collect()
}

fn docker(context: &Option<String>, rest: Vec<String>) -> Invocation {
    let mut args = Vec::new();
    if let Some(name) = context {
        args.extend(["--context".to_owned(), name.clone()]);
    }
    args.extend(rest);
    Invocation {
        program: PathBuf::from("docker"),
        args,
        env: Vec::new(),
        stdin: None,
    }
}

impl Read {
    fn invocation(&self) -> Invocation {
        match self {
            Self::DockerContexts => {
                docker(&None, words(&["context", "ls", "--format", "{{json .}}"]))
            }
            Self::DockerInfo { context } => {
                docker(context, words(&["info", "--format", "{{json .}}"]))
            }
            Self::DockerHost { context } => {
                let mut args = words(&["context", "inspect"]);
                args.extend(context.clone());
                args.extend(words(&["--format", "{{.Endpoints.docker.Host}}"]));
                docker(&None, args)
            }
            Self::GhVersion => gh(words(&["--version"])),
            Self::GhToken => gh(words(&["auth", "token", "--hostname", "github.com"])),
        }
    }

    /// The command line as the person would type it, without the format.
    pub fn shown(&self) -> String {
        shown(&self.invocation())
    }
}

impl Change {
    fn invocation(&self) -> Invocation {
        match self {
            Self::Open { url } => Invocation {
                program: PathBuf::from(if cfg!(target_os = "macos") {
                    "open"
                } else {
                    "xdg-open"
                }),
                args: vec![url.clone()],
                env: Vec::new(),
                stdin: None,
            },
            Self::EnvironmentSecret {
                repository,
                environment,
                name,
                from,
            } => {
                let mut invocation = gh(words(&[
                    "secret",
                    "set",
                    name.as_str(),
                    "--repo",
                    repository.as_str(),
                    "--env",
                    environment.as_str(),
                ]));
                invocation.stdin = Some(Input::File(from.clone()));
                invocation
            }
            Self::RepositorySecret {
                repository,
                name,
                from,
            } => {
                let mut invocation = gh(words(&[
                    "secret",
                    "set",
                    name.as_str(),
                    "--repo",
                    repository.as_str(),
                ]));
                invocation.stdin = Some(Input::File(from.clone()));
                invocation
            }
            Self::BuildFolder {
                context,
                platform,
                tag,
                folder,
            } => docker(
                context,
                // Without --pull, a builder without BuildKit takes the base
                // image it has, of whatever platform, for the one asked for.
                vec![
                    "build".into(),
                    "--pull".into(),
                    "--platform".into(),
                    platform.clone(),
                    "--tag".into(),
                    tag.clone(),
                    folder.display().to_string(),
                ],
            ),
            Self::Push {
                context,
                tag,
                config,
                host,
            } => match config {
                None => docker(context, words(&["push", tag.as_str()])),
                Some(config) => {
                    let mut invocation = docker(
                        if host.is_some() { &None } else { context },
                        words(&["push", tag.as_str()]),
                    );
                    invocation
                        .env
                        .push(("DOCKER_CONFIG".to_owned(), config.display().to_string()));
                    if let Some(host) = host {
                        invocation
                            .env
                            .push(("DOCKER_HOST".to_owned(), host.clone()));
                    }
                    invocation
                }
            },
        }
    }

    pub fn shown(&self) -> String {
        shown(&self.invocation())
    }
}

fn shown(invocation: &Invocation) -> String {
    let mut line = String::new();
    for (key, value) in &invocation.env {
        if !key.starts_with("GH_") {
            line.push_str(&format!("{key}={value} "));
        }
    }
    let program = invocation.program.display().to_string();
    line.push_str(program.rsplit('/').next().unwrap_or(&program));
    for arg in &invocation.args {
        if arg == "--format" || arg.starts_with("{{") {
            continue;
        }
        line.push(' ');
        line.push_str(arg);
    }
    line
}

/// What a program printed and how it ended.
#[derive(Debug, Clone)]
pub struct Output {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    /// What it said went wrong: its lines that begin with an error, two at
    /// most, or its last line, since kind prints its progress first.
    pub fn error_lines(&self) -> String {
        let lines: Vec<&str> = self
            .stderr
            .lines()
            .map(str::trim)
            .filter(|l| l.starts_with("ERROR") || l.starts_with("error") || l.starts_with("Error"))
            .take(2)
            .collect();
        if lines.is_empty() {
            self.stderr
                .lines()
                .map(str::trim)
                .rfind(|l| !l.is_empty())
                .unwrap_or("it printed nothing")
                .to_owned()
        } else {
            lines.join(" / ")
        }
    }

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
    NotInstalled(String),
    #[error("{command} did not answer within {} s", .after.as_secs())]
    TimedOut { command: String, after: Duration },
    #[error("{command} could not be run: {reason}")]
    Failed { command: String, reason: String },
}

/// Runs a read, with no input, and stops it after `limit`.
pub async fn run(read: &Read, limit: Duration) -> Result<Output, Error> {
    spawn(read.invocation(), limit).await
}

/// Runs a change, and stops it after `limit`.
pub async fn change(change: &Change, limit: Duration) -> Result<Output, Error> {
    spawn(change.invocation(), limit).await
}

/// Runs a change, and fails with what it printed when it fails.
pub async fn must(change: &Change, limit: Duration) -> anyhow::Result<Output> {
    let output = self::change(change, limit).await?;
    if !output.success {
        anyhow::bail!("{} failed: {}", change.shown(), output.error_lines());
    }
    Ok(output)
}

async fn spawn(invocation: Invocation, limit: Duration) -> Result<Output, Error> {
    let shown = shown(&invocation);
    let stdin = match &invocation.stdin {
        None => std::process::Stdio::null(),
        Some(Input::File(path)) => match std::fs::File::open(path) {
            Ok(file) => std::process::Stdio::from(file),
            Err(e) => {
                return Err(Error::Failed {
                    command: shown,
                    reason: format!("{}: {e}", path.display()),
                });
            }
        },
    };
    let mut command = tokio::process::Command::new(&invocation.program);
    command
        .args(&invocation.args)
        .envs(invocation.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdin(stdin)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let child = match command.spawn() {
        Ok(child) => child,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(Error::NotInstalled(
                invocation.program.display().to_string(),
            ));
        }
        Err(e) => {
            return Err(Error::Failed {
                command: shown,
                reason: e.to_string(),
            });
        }
    };
    match tokio::time::timeout(limit, child.wait_with_output()).await {
        Err(_) => Err(Error::TimedOut {
            command: shown,
            after: limit,
        }),
        Ok(Err(e)) => Err(Error::Failed {
            command: shown,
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
            Read::DockerHost {
                context: Some("rancher-desktop".into()),
            },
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
                "docker context inspect rancher-desktop",
                "gh --version",
                "gh auth token --hostname github.com",
            ]
        );
    }

    #[test]
    fn the_sample_s_and_the_secret_s_changes_are_those_made_by_hand() {
        let context = Some("rancher-desktop".to_owned());
        let changes = [
            Change::BuildFolder {
                context: context.clone(),
                platform: "linux/amd64".into(),
                tag: "localhost:5001/lab/echo:1.0".into(),
                folder: PathBuf::from("/Users/a/.config/tenir/onboard/lab/echo"),
            },
            Change::Push {
                context: None,
                tag: "localhost:5001/lab/echo:1.0".into(),
                config: None,
                host: None,
            },
            Change::Push {
                context: context.clone(),
                tag: "registry.example.net/lab/echo:1.0".into(),
                config: Some(PathBuf::from("/k/registry-push")),
                host: Some("unix:///Users/a/.rd/docker.sock".into()),
            },
            Change::EnvironmentSecret {
                repository: "alice/tenir-record".into(),
                environment: "tenir-verify".into(),
                name: "TENIR_VERIFY_PRIVATE_KEY".into(),
                from: PathBuf::from("/k/tenir-verify-alice.private-key.pem"),
            },
            Change::RepositorySecret {
                repository: "alice/tenir-record".into(),
                name: "TENIR_VERIFY_PRIVATE_KEY".into(),
                from: PathBuf::from("/k/tenir-verify-alice.private-key.pem"),
            },
        ];
        let lines: Vec<String> = changes.iter().map(Change::shown).collect();
        assert_eq!(
            lines,
            [
                "docker --context rancher-desktop build --pull --platform linux/amd64 --tag localhost:5001/lab/echo:1.0 /Users/a/.config/tenir/onboard/lab/echo",
                "docker push localhost:5001/lab/echo:1.0",
                "DOCKER_CONFIG=/k/registry-push DOCKER_HOST=unix:///Users/a/.rd/docker.sock docker push registry.example.net/lab/echo:1.0",
                "gh secret set TENIR_VERIFY_PRIVATE_KEY --repo alice/tenir-record --env tenir-verify",
                "gh secret set TENIR_VERIFY_PRIVATE_KEY --repo alice/tenir-record",
            ]
        );
    }

    #[tokio::test]
    async fn a_file_on_standard_input_reaches_the_program_and_a_missing_one_is_said() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let file = dir.path().join("in");
        std::fs::write(&file, "the file's own words\n").expect("file");
        let read = |path: PathBuf| Invocation {
            program: PathBuf::from("/bin/sh"),
            args: vec!["-c".into(), "read -r line; printf '%s' \"$line\"".into()],
            env: Vec::new(),
            stdin: Some(Input::File(path)),
        };
        let output = spawn(read(file), Duration::from_secs(10))
            .await
            .expect("ran");
        assert_eq!(output.stdout, "the file's own words");
        let missing = spawn(read(dir.path().join("none")), Duration::from_secs(10)).await;
        assert!(
            matches!(&missing, Err(Error::Failed { reason, .. }) if reason.contains("none")),
            "{missing:?}"
        );
    }

    #[test]
    fn a_failure_is_told_by_its_error_lines_not_kind_s_progress() {
        let kind = Output {
            success: false,
            stdout: String::new(),
            stderr: "Creating cluster \"onb41\" ...\n \u{2022} Ensuring node image\nERROR: failed to create cluster: failed to init node with kubeadm\nCommand Output: I1128 init.go:123]\nerror: your configuration file uses an old API spec: \"kubeadm.k8s.io/v1beta3\"\nmore\n".to_owned(),
        };
        assert_eq!(
            kind.error_lines(),
            "ERROR: failed to create cluster: failed to init node with kubeadm / error: your configuration file uses an old API spec: \"kubeadm.k8s.io/v1beta3\""
        );
        let quiet = Output {
            success: false,
            stdout: String::new(),
            stderr: "first\nlast line\n\n".to_owned(),
        };
        assert_eq!(quiet.error_lines(), "last line");
    }
}
