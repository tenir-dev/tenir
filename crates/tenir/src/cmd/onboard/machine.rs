// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The machine: whether Docker answers, and through which context; its
//! memory, CPUs and kernel against the quickstart's table; the architecture.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::exec::{self, Read};
use super::finding::{Choice, Finding, Probe};

/// The platform needs about 8 GiB; Docker given 8 GiB reports a little less.
const MEMORY_BYTES: u64 = 7_500 * 1024 * 1024;
/// The platform's requests come to more than 4 CPUs before Kubernetes' own.
const CPUS: u64 = 6;
const LIMIT: Duration = Duration::from_secs(15);

/// A Docker context, as `docker context ls` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DockerContext {
    #[serde(alias = "Name")]
    pub name: String,
    #[serde(alias = "Current", default)]
    pub current: bool,
    #[serde(alias = "DockerEndpoint", default)]
    pub endpoint: String,
}

/// What `docker info` gave.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Docker {
    pub version: String,
    pub operating_system: String,
    pub memory_bytes: u64,
    pub cpus: u64,
    pub kernel: String,
    pub architecture: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Observed {
    pub contexts: Vec<DockerContext>,
    /// The context the probe read Docker through.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub docker: Option<Docker>,
}

pub async fn probe(context: Option<&str>) -> (Vec<Finding>, Observed) {
    let contexts = exec::run(&Read::DockerContexts, LIMIT).await;
    let info = exec::run(
        &Read::DockerInfo {
            context: context.map(str::to_owned),
        },
        LIMIT,
    )
    .await;
    judge(context, contexts, info, &socket)
}

/// The socket a context's endpoint names, when it is a Unix socket that is
/// there, its links followed: two contexts on one socket are one Docker.
fn socket(endpoint: &str) -> Option<PathBuf> {
    let path = endpoint.strip_prefix("unix://")?;
    std::fs::canonicalize(Path::new(path)).ok()
}

pub fn judge(
    chosen: Option<&str>,
    contexts: Result<exec::Output, exec::Error>,
    info: Result<exec::Output, exec::Error>,
    socket: &dyn Fn(&str) -> Option<PathBuf>,
) -> (Vec<Finding>, Observed) {
    let mut observed = Observed::default();
    let id = "machine.docker";
    let unread = |observed: Observed, finding: Finding| {
        let mut findings = vec![finding];
        findings.extend(not_read("Docker does not answer"));
        (findings, observed)
    };
    if matches!(contexts, Err(exec::Error::NotInstalled(_)))
        || matches!(info, Err(exec::Error::NotInstalled(_)))
    {
        return unread(
            observed,
            Finding::missing(
                id,
                Probe::Machine,
                "Docker is not installed, or not on the PATH.",
                "install Docker Desktop, Rancher Desktop or OrbStack, or Docker Engine on Linux, \
                 then run tenir onboard discover again",
            ),
        );
    }
    observed.contexts = match &contexts {
        Ok(output) if output.success => output
            .stdout
            .lines()
            .filter_map(|line| serde_json::from_str(line.trim()).ok())
            .collect(),
        _ => Vec::new(),
    };
    let current = observed
        .contexts
        .iter()
        .find(|c| c.current)
        .map(|c| c.name.clone());
    let context = chosen.map(str::to_owned).or(current.clone());
    observed.context.clone_from(&context);
    let named = context.as_deref().unwrap_or("default");
    if let Some(chosen) = chosen
        && !observed.contexts.is_empty()
        && !observed.contexts.iter().any(|c| c.name == chosen)
    {
        let names = names(&observed.contexts);
        return unread(
            observed,
            Finding::missing(
                id,
                Probe::Machine,
                format!("There is no Docker context {chosen}."),
                format!("choose one of {names} with --docker-context"),
            ),
        );
    }
    // The other Dockers: contexts on a socket that is there, once each,
    // and not on the socket of the context in use.
    let in_use = observed
        .contexts
        .iter()
        .find(|c| Some(c.name.as_str()) == context.as_deref())
        .and_then(|c| socket(&c.endpoint));
    let mut seen: Vec<PathBuf> = in_use.into_iter().collect();
    let mut others: Vec<String> = Vec::new();
    for c in &observed.contexts {
        if let Some(path) = socket(&c.endpoint)
            && !seen.contains(&path)
        {
            seen.push(path);
            others.push(c.name.clone());
        }
    }
    let docker = match info {
        Err(exec::Error::TimedOut { after, .. }) => {
            return unread(
                observed,
                Finding::missing(
                    id,
                    Probe::Machine,
                    format!(
                        "Docker did not answer within {} s, through the context {named}.",
                        after.as_secs()
                    ),
                    format!(
                        "{}, then run tenir onboard discover again",
                        start(named, &others)
                    ),
                ),
            );
        }
        Err(e) => {
            return unread(
                observed,
                Finding::unknown(
                    id,
                    Probe::Machine,
                    format!("Docker could not be read: {e}."),
                ),
            );
        }
        Ok(output) => match parse_info(&output.stdout) {
            Some(docker) if output.success => docker,
            _ => {
                let why = output.first_error_line();
                return unread(
                    observed,
                    Finding::missing(
                        id,
                        Probe::Machine,
                        format!("Docker does not answer through the context {named}: {why}"),
                        format!(
                            "{}, then run tenir onboard discover again",
                            start(named, &others)
                        ),
                    ),
                );
            }
        },
    };
    let mut findings = Vec::new();
    let answers = format!(
        "Docker {} answers through the context {named}, on {}.",
        docker.version, docker.operating_system
    );
    if chosen.is_none() && !others.is_empty() {
        let mut options = vec![named.to_owned()];
        options.extend(others.iter().cloned());
        findings.push(Finding::choose(
            id,
            Probe::Machine,
            format!(
                "{answers} Another Docker is here too: {}.",
                others.join(", ")
            ),
            Choice {
                flag: "--docker-context",
                default: named.to_owned(),
                options,
            },
        ));
    } else {
        findings.push(Finding::found(id, Probe::Machine, answers));
    }
    findings.extend(resources(&docker));
    observed.docker = Some(docker);
    (findings, observed)
}

fn names(contexts: &[DockerContext]) -> String {
    contexts
        .iter()
        .map(|c| c.name.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// How to start the Docker a context names, and the others that run.
fn start(context: &str, others: &[String]) -> String {
    let how = match context {
        "rancher-desktop" => "start Rancher Desktop".to_owned(),
        "desktop-linux" => "start Docker Desktop".to_owned(),
        "orbstack" => "start OrbStack".to_owned(),
        "colima" => "run colima start".to_owned(),
        "default" if cfg!(target_os = "linux") => {
            "start Docker: sudo systemctl start docker".to_owned()
        }
        "default" => {
            "start Docker Desktop, or the Docker that /var/run/docker.sock leads to".to_owned()
        }
        other => format!("start the Docker that the context {other} names"),
    };
    match others {
        [] => how,
        [one] => format!("{how}, or use the one that is there: --docker-context {one}"),
        many => format!(
            "{how}, or use one that is there with --docker-context: {}",
            many.join(", ")
        ),
    }
}

fn parse_info(stdout: &str) -> Option<Docker> {
    let info: serde_json::Value = serde_json::from_str(stdout.trim()).ok()?;
    let text = |key: &str| info[key].as_str().unwrap_or_default().to_owned();
    let version = text("ServerVersion");
    if version.is_empty() {
        return None;
    }
    Some(Docker {
        version,
        operating_system: text("OperatingSystem"),
        memory_bytes: info["MemTotal"].as_u64().unwrap_or_default(),
        cpus: info["NCPU"].as_u64().unwrap_or_default(),
        kernel: text("KernelVersion"),
        architecture: text("Architecture"),
    })
}

fn not_read(why: &str) -> Vec<Finding> {
    [
        "machine.memory",
        "machine.cpus",
        "machine.kernel",
        "machine.architecture",
    ]
    .into_iter()
    .map(|id| Finding::unknown(id, Probe::Machine, format!("Not read: {why}.")))
    .collect()
}

fn gib(bytes: u64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let gib = bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    format!("{gib:.1} GiB")
}

fn resources(docker: &Docker) -> Vec<Finding> {
    let mut findings = Vec::new();
    findings.push(if docker.memory_bytes >= MEMORY_BYTES {
        Finding::found(
            "machine.memory",
            Probe::Machine,
            format!(
                "Docker has {} of memory; the platform needs about 8 GiB.",
                gib(docker.memory_bytes)
            ),
        )
    } else {
        Finding::missing(
            "machine.memory",
            Probe::Machine,
            format!(
                "Docker has {} of memory; the platform needs about 8 GiB.",
                gib(docker.memory_bytes)
            ),
            "give Docker 8 GiB of memory or more in its settings, then run tenir onboard discover again",
        )
    });
    let cpus = format!(
        "Docker has {} CPUs; the platform's requests come to more than 4, so it needs {CPUS} or more.",
        docker.cpus
    );
    findings.push(if docker.cpus >= CPUS {
        Finding::found("machine.cpus", Probe::Machine, cpus)
    } else {
        Finding::missing(
            "machine.cpus",
            Probe::Machine,
            cpus,
            format!(
                "give Docker {CPUS} CPUs or more in its settings, then run tenir onboard discover again"
            ),
        )
    });
    let needs = "Agent Substrate needs 6.7 or newer, or 6.6.23 or newer in the 6.6 series";
    findings.push(match kernel(&docker.kernel) {
        None => Finding::unknown(
            "machine.kernel",
            Probe::Machine,
            format!(
                "Docker's kernel is {:?}, which is not a version this reads; {needs}.",
                docker.kernel
            ),
        ),
        Some(version) if kernel_fits(version) => Finding::found(
            "machine.kernel",
            Probe::Machine,
            format!("Docker's kernel is {}; {needs}.", docker.kernel),
        ),
        Some(_) => Finding::missing(
            "machine.kernel",
            Probe::Machine,
            format!("Docker's kernel is {}; {needs}.", docker.kernel),
            "update Docker, or its virtual machine, to one with a newer kernel",
        ),
    });
    findings.push(match architecture(&docker.architecture) {
        Some(arch) => Finding::found(
            "machine.architecture",
            Probe::Machine,
            format!("Docker runs {arch}, which the packs' images exist for."),
        ),
        None => Finding::missing(
            "machine.architecture",
            Probe::Machine,
            format!(
                "Docker runs {}; the packs' images exist for amd64 and arm64 alone.",
                docker.architecture
            ),
            "use a machine on amd64 or arm64",
        ),
    });
    findings
}

/// The architecture as the packs' images name it.
pub fn architecture(docker: &str) -> Option<&'static str> {
    match docker {
        "aarch64" | "arm64" => Some("arm64"),
        "x86_64" | "amd64" => Some("amd64"),
        _ => None,
    }
}

/// The kernel's major, minor and patch, from a release such as `6.6.87.2-microsoft-standard`.
fn kernel(release: &str) -> Option<(u32, u32, u32)> {
    let digits: Vec<u32> = release
        .split(|c: char| !c.is_ascii_digit())
        .take(3)
        .map(|part| part.parse().ok())
        .collect::<Option<_>>()?;
    match digits.as_slice() {
        [major, minor, patch] => Some((*major, *minor, *patch)),
        [major, minor] => Some((*major, *minor, 0)),
        _ => None,
    }
}

fn kernel_fits((major, minor, patch): (u32, u32, u32)) -> bool {
    (major, minor) >= (6, 7) || ((major, minor) == (6, 6) && patch >= 23)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::onboard::finding::{FixBy, Status};

    fn ok(stdout: &str) -> Result<exec::Output, exec::Error> {
        Ok(exec::Output {
            success: true,
            stdout: stdout.to_owned(),
            stderr: String::new(),
        })
    }

    fn failed(stderr: &str) -> Result<exec::Output, exec::Error> {
        Ok(exec::Output {
            success: false,
            stdout: r#"{"ServerVersion":"","ServerErrors":null}"#.to_owned(),
            stderr: stderr.to_owned(),
        })
    }

    const CONTEXTS: &str = r#"{"Current":false,"DockerEndpoint":"unix:///var/run/docker.sock","Name":"default"}
{"Current":true,"DockerEndpoint":"unix:///Users/a/.rd/docker.sock","Name":"rancher-desktop"}
"#;

    const INFO: &str = r#"{"ServerVersion":"29.9.2","MemTotal":25159090176,"NCPU":10,"KernelVersion":"6.18.60-0-virt","Architecture":"aarch64","OperatingSystem":"Alpine Linux v3.24"}"#;

    /// Rancher's socket is there; Docker Desktop's, which `default` leads to, is not.
    fn only_rancher(endpoint: &str) -> Option<PathBuf> {
        (endpoint == "unix:///Users/a/.rd/docker.sock")
            .then(|| PathBuf::from("/Users/a/.rd/docker.sock"))
    }

    fn both(endpoint: &str) -> Option<PathBuf> {
        endpoint.strip_prefix("unix://").map(PathBuf::from)
    }

    fn by_id<'a>(findings: &'a [Finding], id: &str) -> &'a Finding {
        findings.iter().find(|f| f.id == id).expect(id)
    }

    #[test]
    fn found_when_docker_answers_with_enough() {
        let (findings, observed) = judge(None, ok(CONTEXTS), ok(INFO), &only_rancher);
        for f in &findings {
            assert_eq!(f.status, Status::Found, "{f:?}");
        }
        assert_eq!(
            by_id(&findings, "machine.docker").what,
            "Docker 29.9.2 answers through the context rancher-desktop, on Alpine Linux v3.24."
        );
        assert_eq!(observed.context.as_deref(), Some("rancher-desktop"));
        assert_eq!(observed.docker.expect("docker").cpus, 10);
    }

    #[test]
    fn missing_when_docker_is_stopped_with_its_fix() {
        let contexts = r#"{"Current":true,"DockerEndpoint":"unix:///Users/a/.rd/docker.sock","Name":"rancher-desktop"}"#;
        let (findings, _) = judge(
            None,
            ok(contexts),
            failed(
                "Cannot connect to the Docker daemon at unix:///Users/a/.rd/docker.sock. Is the docker daemon running?",
            ),
            &|_| None,
        );
        let docker = by_id(&findings, "machine.docker");
        assert_eq!(docker.status, Status::Missing);
        assert_eq!(docker.fix_by, Some(FixBy::Person));
        assert!(docker.blocks());
        assert_eq!(
            docker.fix.as_deref(),
            Some("start Rancher Desktop, then run tenir onboard discover again")
        );
        assert!(
            docker.what.contains("Is the docker daemon running?"),
            "{}",
            docker.what
        );
        for id in [
            "machine.memory",
            "machine.cpus",
            "machine.kernel",
            "machine.architecture",
        ] {
            assert_eq!(by_id(&findings, id).status, Status::Unknown);
        }
    }

    #[test]
    fn a_stopped_docker_names_the_one_that_is_there() {
        let contexts = r#"{"Current":true,"DockerEndpoint":"unix:///Users/a/.docker/run/docker.sock","Name":"desktop-linux"}
{"Current":false,"DockerEndpoint":"unix:///Users/a/.rd/docker.sock","Name":"rancher-desktop"}"#;
        let (findings, _) = judge(
            None,
            ok(contexts),
            failed("failed to connect to the docker API"),
            &only_rancher,
        );
        assert_eq!(
            by_id(&findings, "machine.docker").fix.as_deref(),
            Some(
                "start Docker Desktop, or use the one that is there: --docker-context rancher-desktop, \
                 then run tenir onboard discover again"
            )
        );
    }

    #[test]
    fn missing_when_docker_is_not_installed() {
        let (findings, _) = judge(
            None,
            Err(exec::Error::NotInstalled("docker".into())),
            Err(exec::Error::NotInstalled("docker".into())),
            &both,
        );
        let docker = by_id(&findings, "machine.docker");
        assert_eq!(docker.status, Status::Missing);
        assert!(
            docker
                .fix
                .as_deref()
                .is_some_and(|f| f.starts_with("install Docker"))
        );
    }

    #[test]
    fn choose_when_two_dockers_are_here() {
        let (findings, _) = judge(None, ok(CONTEXTS), ok(INFO), &both);
        let docker = by_id(&findings, "machine.docker");
        assert_eq!(docker.status, Status::Choose);
        let choice = docker.choice.as_ref().expect("choice");
        assert_eq!(choice.flag, "--docker-context");
        assert_eq!(choice.default, "rancher-desktop");
        assert_eq!(choice.options, ["rancher-desktop", "default"]);
        // Chosen, it is found.
        let (findings, _) = judge(Some("rancher-desktop"), ok(CONTEXTS), ok(INFO), &both);
        assert_eq!(by_id(&findings, "machine.docker").status, Status::Found);
    }

    #[test]
    fn two_contexts_on_one_socket_are_one_docker() {
        let contexts = r#"{"Current":false,"DockerEndpoint":"unix:///var/run/docker.sock","Name":"default"}
{"Current":true,"DockerEndpoint":"unix:///Users/a/.docker/run/docker.sock","Name":"desktop-linux"}"#;
        let same = |_: &str| Some(PathBuf::from("/Users/a/.docker/run/docker.sock"));
        let (findings, _) = judge(None, ok(contexts), ok(INFO), &same);
        assert_eq!(by_id(&findings, "machine.docker").status, Status::Found);
    }

    #[test]
    fn too_little_is_missing() {
        let small = r#"{"ServerVersion":"27.0","MemTotal":4100000000,"NCPU":4,"KernelVersion":"6.6.12-linuxkit","Architecture":"x86_64","OperatingSystem":"Docker Desktop"}"#;
        let (findings, _) = judge(None, ok(CONTEXTS), ok(small), &only_rancher);
        for id in ["machine.memory", "machine.cpus", "machine.kernel"] {
            let f = by_id(&findings, id);
            assert_eq!(f.status, Status::Missing, "{f:?}");
            assert!(f.blocks());
        }
        assert_eq!(
            by_id(&findings, "machine.architecture").status,
            Status::Found
        );
        let odd = INFO.replace("aarch64", "riscv64");
        let (findings, _) = judge(None, ok(CONTEXTS), ok(&odd), &only_rancher);
        assert_eq!(
            by_id(&findings, "machine.architecture").status,
            Status::Missing
        );
    }

    #[test]
    fn kernels_against_the_table() {
        for (release, fits) in [
            ("6.7.0", true),
            ("6.18.60-0-virt", true),
            ("6.6.23", true),
            ("6.6.87.2-microsoft-standard-WSL2", true),
            ("6.6.22-linuxkit", false),
            ("6.5.13", false),
            ("5.15.0", false),
            ("7.0", true),
        ] {
            assert_eq!(kernel(release).map(kernel_fits), Some(fits), "{release}");
        }
        assert_eq!(kernel("linux"), None);
    }
}
