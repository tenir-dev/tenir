// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The programs onboarding runs, `docker`, `gh` and `kind`, each with a time
//! limit. A probe can run only the reads listed in [`Read`], so `discover`
//! cannot change the machine through a program, not even by a mistake added
//! later. A step runs the changes listed in [`Change`], and nothing else.
//! A key that a program needs is the file itself on its standard input, so
//! it never passes through Tenir.

use std::path::{Path, PathBuf};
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
    /// `kind version`, of the kind on the PATH or at a path.
    KindVersion { kind: PathBuf },
    /// `kind get nodes`: a cluster's node containers.
    KindNodes {
        kind: PathBuf,
        context: Option<String>,
        cluster: String,
    },
    /// `docker image inspect`: an image's labels, if Docker has it.
    DockerImage {
        context: Option<String>,
        image: String,
    },
}

/// A change a step makes to the machine, by what it changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// `docker run` of a registry, published on this machine's loopback
    /// alone, restarted with Docker, and labelled with its cluster.
    StartRegistry {
        context: Option<String>,
        name: String,
        port: u16,
        image: String,
        cluster: String,
    },
    /// `docker start` of stopped containers.
    Start {
        context: Option<String>,
        names: Vec<String>,
    },
    /// `kind create cluster` from a config file and a node image, on a
    /// Docker network of its own.
    CreateCluster {
        kind: PathBuf,
        context: Option<String>,
        cluster: String,
        network: String,
        config: PathBuf,
        image: String,
    },
    /// `docker exec <node> sysctl -q`, with `-e` when the setting may not be
    /// there, as for IPv6 on an IPv4 host.
    Sysctl {
        context: Option<String>,
        node: String,
        setting: String,
        if_there: bool,
    },
    /// A file written into a node: `docker exec -i <node>`, which makes its
    /// folder and copies standard input there.
    NodeFile {
        context: Option<String>,
        node: String,
        dir: String,
        name: String,
        contents: String,
    },
    /// `docker network connect --alias`.
    Connect {
        context: Option<String>,
        network: String,
        container: String,
        alias: String,
    },
    /// `kind delete cluster`.
    DeleteCluster {
        kind: PathBuf,
        context: Option<String>,
        cluster: String,
    },
    /// `docker rm -f` of a container.
    Remove {
        context: Option<String>,
        name: String,
    },
    /// `docker network rm`.
    RemoveNetwork {
        context: Option<String>,
        network: String,
    },
    /// The person's browser at an address: `open` on macOS, `xdg-open` elsewhere.
    Open { url: String },
    /// `docker build` of an image from a build file on standard input, with
    /// no context, and a label.
    BuildImage {
        context: Option<String>,
        tag: String,
        label: String,
        dockerfile: String,
    },
    /// The group of Docker's socket, as a container sees it: `stat` in a
    /// container that is removed once it ends.
    SocketGroup {
        context: Option<String>,
        image: String,
    },
    /// `docker run -d` of the gate's runner: restarted with Docker, labelled
    /// with its cluster, on the cluster's network, with Docker's socket and
    /// its group, and its work folder at the same path inside and out.
    StartRunner {
        context: Option<String>,
        name: String,
        cluster: String,
        network: String,
        socket_group: u32,
        work: PathBuf,
        image: String,
        script: String,
    },
    /// `gh secret set` of an environment's secret, from a file that is
    /// `gh`'s standard input; `gh` seals it for the environment's key.
    EnvironmentSecret {
        repository: String,
        environment: String,
        name: String,
        from: PathBuf,
    },
    /// `docker build` of an image from a folder that holds its build file.
    BuildFolder {
        context: Option<String>,
        tag: String,
        folder: PathBuf,
    },
    /// `docker push` of an image to its registry.
    Push {
        context: Option<String>,
        tag: String,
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
    /// Text that Tenir writes to it.
    Text(String),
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

/// Docker's socket, as the runner's container and the socket's group see it.
const DOCKER_SOCKET: &str = "/var/run/docker.sock";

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

/// Kind runs `docker` itself, so it gets the Docker context in its environment.
fn kind(kind: &Path, context: &Option<String>, args: Vec<String>) -> Invocation {
    let mut env = Vec::new();
    if let Some(name) = context {
        env.push(("DOCKER_CONTEXT".to_owned(), name.clone()));
    }
    Invocation {
        program: kind.to_path_buf(),
        args,
        env,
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
            Self::DockerContainers { context } => docker(
                context,
                words(&["ps", "-a", "--no-trunc", "--format", "{{json .}}"]),
            ),
            Self::GhVersion => gh(words(&["--version"])),
            Self::GhToken => gh(words(&["auth", "token", "--hostname", "github.com"])),
            Self::KindVersion { kind: path } => kind(path, &None, words(&["version"])),
            Self::KindNodes {
                kind: path,
                context,
                cluster,
            } => kind(
                path,
                context,
                words(&["get", "nodes", "--name", cluster.as_str()]),
            ),
            Self::DockerImage { context, image } => docker(
                context,
                words(&[
                    "image",
                    "inspect",
                    "--format",
                    "{{json .Config.Labels}}",
                    image.as_str(),
                ]),
            ),
        }
    }

    /// The command line as the person would type it, without the format.
    #[cfg(test)]
    pub fn shown(&self) -> String {
        shown(&self.invocation())
    }
}

impl Change {
    fn invocation(&self) -> Invocation {
        match self {
            Self::StartRegistry {
                context,
                name,
                port,
                image,
                cluster,
            } => docker(
                context,
                vec![
                    "run".into(),
                    "-d".into(),
                    "--restart=always".into(),
                    "--label".into(),
                    format!("{}={cluster}", super::kind::LABEL),
                    "-p".into(),
                    format!("127.0.0.1:{port}:5000"),
                    "-p".into(),
                    format!("[::1]:{port}:5000"),
                    "--network".into(),
                    "bridge".into(),
                    "--name".into(),
                    name.clone(),
                    image.clone(),
                ],
            ),
            Self::Start { context, names } => {
                let mut args = words(&["start"]);
                args.extend(names.iter().cloned());
                docker(context, args)
            }
            Self::CreateCluster {
                kind: path,
                context,
                cluster,
                network,
                config,
                image,
            } => {
                let mut invocation = kind(
                    path,
                    context,
                    vec![
                        "create".into(),
                        "cluster".into(),
                        "--name".into(),
                        cluster.clone(),
                        "--config".into(),
                        config.display().to_string(),
                        "--image".into(),
                        image.clone(),
                    ],
                );
                invocation.env.push((
                    "KIND_EXPERIMENTAL_DOCKER_NETWORK".to_owned(),
                    network.clone(),
                ));
                invocation
            }
            Self::Sysctl {
                context,
                node,
                setting,
                if_there,
            } => {
                let mut args = vec!["exec".into(), node.clone(), "sysctl".into(), "-q".into()];
                if *if_there {
                    args.push("-e".into());
                }
                args.push(setting.clone());
                docker(context, args)
            }
            Self::NodeFile {
                context,
                node,
                dir,
                name,
                contents,
            } => {
                let mut invocation = docker(
                    context,
                    vec![
                        "exec".into(),
                        "-i".into(),
                        node.clone(),
                        "sh".into(),
                        "-c".into(),
                        "mkdir -p \"$1\" && cp /dev/stdin \"$1/$2\"".into(),
                        "sh".into(),
                        dir.clone(),
                        name.clone(),
                    ],
                );
                invocation.stdin = Some(Input::Text(contents.clone()));
                invocation
            }
            Self::Connect {
                context,
                network,
                container,
                alias,
            } => docker(
                context,
                vec![
                    "network".into(),
                    "connect".into(),
                    "--alias".into(),
                    alias.clone(),
                    network.clone(),
                    container.clone(),
                ],
            ),
            Self::DeleteCluster {
                kind: path,
                context,
                cluster,
            } => kind(
                path,
                context,
                words(&["delete", "cluster", "--name", cluster.as_str()]),
            ),
            Self::Remove { context, name } => docker(context, words(&["rm", "-f", name.as_str()])),
            Self::RemoveNetwork { context, network } => {
                docker(context, words(&["network", "rm", network.as_str()]))
            }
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
            Self::BuildImage {
                context,
                tag,
                label,
                dockerfile,
            } => {
                let mut invocation = docker(
                    context,
                    vec![
                        "build".into(),
                        "--tag".into(),
                        tag.clone(),
                        "--label".into(),
                        label.clone(),
                        "-".into(),
                    ],
                );
                invocation.stdin = Some(Input::Text(dockerfile.clone()));
                invocation
            }
            Self::SocketGroup { context, image } => docker(
                context,
                vec![
                    "run".into(),
                    "--rm".into(),
                    "--volume".into(),
                    format!("{DOCKER_SOCKET}:{DOCKER_SOCKET}"),
                    "--entrypoint".into(),
                    "stat".into(),
                    image.clone(),
                    "-c".into(),
                    "%g".into(),
                    DOCKER_SOCKET.into(),
                ],
            ),
            Self::StartRunner {
                context,
                name,
                cluster,
                network,
                socket_group,
                work,
                image,
                script,
            } => {
                let work = work.display();
                docker(
                    context,
                    vec![
                        "run".into(),
                        "-d".into(),
                        "--name".into(),
                        name.clone(),
                        "--restart=unless-stopped".into(),
                        "--label".into(),
                        format!("{}={cluster}", super::kind::LABEL),
                        "--network".into(),
                        network.clone(),
                        "--volume".into(),
                        format!("{DOCKER_SOCKET}:{DOCKER_SOCKET}"),
                        "--group-add".into(),
                        socket_group.to_string(),
                        "--volume".into(),
                        format!("{work}:{work}"),
                        "--entrypoint".into(),
                        "sh".into(),
                        image.clone(),
                        "-c".into(),
                        script.clone(),
                    ],
                )
            }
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
            Self::BuildFolder {
                context,
                tag,
                folder,
            } => docker(
                context,
                vec![
                    "build".into(),
                    "--tag".into(),
                    tag.clone(),
                    folder.display().to_string(),
                ],
            ),
            Self::Push { context, tag } => docker(context, words(&["push", tag.as_str()])),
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
    use tokio::io::AsyncWriteExt as _;
    let shown = shown(&invocation);
    let stdin = match &invocation.stdin {
        None => std::process::Stdio::null(),
        Some(Input::Text(_)) => std::process::Stdio::piped(),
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
    let mut child = match command.spawn() {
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
    if let (Some(Input::Text(text)), Some(mut stdin)) = (&invocation.stdin, child.stdin.take())
        && let Err(e) = stdin.write_all(text.as_bytes()).await
    {
        return Err(Error::Failed {
            command: shown,
            reason: e.to_string(),
        });
    }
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
        let kind = PathBuf::from("/home/a/.config/tenir/tools/kind-v0.33.0");
        let reads = [
            Read::DockerContexts,
            Read::DockerInfo { context: None },
            Read::DockerInfo {
                context: Some("rancher-desktop".into()),
            },
            Read::DockerContainers { context: None },
            Read::GhVersion,
            Read::GhToken,
            Read::KindVersion {
                kind: PathBuf::from("kind"),
            },
            Read::KindNodes {
                kind: kind.clone(),
                context: Some("rancher-desktop".into()),
                cluster: "tenir".into(),
            },
            Read::DockerImage {
                context: None,
                image: "tenir-onboard-runner:2.338.2-gh2.105.0".into(),
            },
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
                "kind version",
                "DOCKER_CONTEXT=rancher-desktop kind-v0.33.0 get nodes --name tenir",
                "docker image inspect tenir-onboard-runner:2.338.2-gh2.105.0",
            ]
        );
    }

    #[test]
    fn the_runner_s_the_sample_s_and_the_secret_s_changes_are_those_made_by_hand() {
        let context = Some("rancher-desktop".to_owned());
        let changes = [
            Change::BuildImage {
                context: context.clone(),
                tag: "tenir-onboard-runner:1".into(),
                label: "dev.tenir.onboard.dockerfile=abc".into(),
                dockerfile: "FROM scratch\n".into(),
            },
            Change::SocketGroup {
                context: None,
                image: "tenir-onboard-runner:1".into(),
            },
            Change::StartRunner {
                context: None,
                name: "tenir-lab-runner".into(),
                cluster: "lab".into(),
                network: "lab".into(),
                socket_group: 102,
                work: PathBuf::from("/Users/a/.config/tenir/onboard/lab/runner"),
                image: "tenir-onboard-runner:1".into(),
                script: "exec ./run.sh".into(),
            },
            Change::BuildFolder {
                context: context.clone(),
                tag: "localhost:5001/lab/echo:1.0".into(),
                folder: PathBuf::from("/Users/a/.config/tenir/onboard/lab/echo"),
            },
            Change::Push {
                context: None,
                tag: "localhost:5001/lab/echo:1.0".into(),
            },
            Change::EnvironmentSecret {
                repository: "alice/tenir-record".into(),
                environment: "tenir-verify".into(),
                name: "TENIR_VERIFY_PRIVATE_KEY".into(),
                from: PathBuf::from("/k/tenir-verify-alice.private-key.pem"),
            },
        ];
        let lines: Vec<String> = changes.iter().map(Change::shown).collect();
        assert_eq!(
            lines,
            [
                "docker --context rancher-desktop build --tag tenir-onboard-runner:1 --label dev.tenir.onboard.dockerfile=abc -",
                "docker run --rm --volume /var/run/docker.sock:/var/run/docker.sock --entrypoint stat tenir-onboard-runner:1 -c %g /var/run/docker.sock",
                "docker run -d --name tenir-lab-runner --restart=unless-stopped --label dev.tenir.onboard.cluster=lab --network lab --volume /var/run/docker.sock:/var/run/docker.sock --group-add 102 --volume /Users/a/.config/tenir/onboard/lab/runner:/Users/a/.config/tenir/onboard/lab/runner --entrypoint sh tenir-onboard-runner:1 -c exec ./run.sh",
                "docker --context rancher-desktop build --tag localhost:5001/lab/echo:1.0 /Users/a/.config/tenir/onboard/lab/echo",
                "docker push localhost:5001/lab/echo:1.0",
                "gh secret set TENIR_VERIFY_PRIVATE_KEY --repo alice/tenir-record --env tenir-verify",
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

    #[test]
    fn the_changes_are_the_script_s() {
        let context = Some("rancher-desktop".to_owned());
        let kind = PathBuf::from("kind");
        let changes = [
            Change::StartRegistry {
                context: None,
                name: "tenir-registry".into(),
                port: 5001,
                image: "registry:3@sha256:abc".into(),
                cluster: "tenir".into(),
            },
            Change::CreateCluster {
                kind: kind.clone(),
                context: context.clone(),
                cluster: "tenir".into(),
                network: "tenir".into(),
                config: PathBuf::from("/t/kind-config.yaml"),
                image: "kindest/node:v1.37.0@sha256:def".into(),
            },
            Change::Sysctl {
                context: None,
                node: "tenir-control-plane".into(),
                setting: "net.ipv6.conf.all.proxy_ndp=1".into(),
                if_there: true,
            },
            Change::NodeFile {
                context: None,
                node: "tenir-control-plane".into(),
                dir: "/etc/containerd/certs.d/localhost:5001".into(),
                name: "hosts.toml".into(),
                contents: String::new(),
            },
            Change::Connect {
                context: None,
                network: "tenir".into(),
                container: "tenir-registry".into(),
                alias: "kind-registry".into(),
            },
        ];
        let lines: Vec<String> = changes.iter().map(Change::shown).collect();
        assert_eq!(
            lines,
            [
                "docker run -d --restart=always --label dev.tenir.onboard.cluster=tenir -p 127.0.0.1:5001:5000 -p [::1]:5001:5000 --network bridge --name tenir-registry registry:3@sha256:abc",
                "DOCKER_CONTEXT=rancher-desktop KIND_EXPERIMENTAL_DOCKER_NETWORK=tenir kind create cluster --name tenir --config /t/kind-config.yaml --image kindest/node:v1.37.0@sha256:def",
                "docker exec tenir-control-plane sysctl -q -e net.ipv6.conf.all.proxy_ndp=1",
                "docker exec -i tenir-control-plane sh -c mkdir -p \"$1\" && cp /dev/stdin \"$1/$2\" sh /etc/containerd/certs.d/localhost:5001 hosts.toml",
                "docker network connect --alias kind-registry tenir tenir-registry",
            ]
        );
    }
}
