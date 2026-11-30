// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The step `runner`: the gate's runner on kind. GitHub's own runners cannot
//! read the kind cluster's registry, so the gate would fail a placement
//! closed. So the gate's job runs on a runner in a container on this
//! machine, on the cluster's Docker network, registered to the record
//! repository alone, with the label that the record's workflow asks for.
//! The job runs `tenir verify` by `docker run` through Docker's socket,
//! with `--network host`, where the charter's `localhost:<port>` is the
//! registry. The container holds Docker's socket, so a public record
//! repository, whose pull requests anyone may open, is refused.
//!
//! The runner's image is GitHub's runner image and a `gh` checked by its
//! release's sum, which the gate's workflow calls. Until a release of Tenir
//! publishes that image, it is built on this machine, in [`image`] alone,
//! so that a pinned published image replaces it there. Docker resolves the
//! job's mounts on its own host, so the work folder, which holds the job's
//! HOME too, is mounted at the same path inside and out. The registration
//! token goes through a file of the person's alone, which the container
//! reads and deletes. `tenir onboard down` removes the runner from the
//! record repository and its container from Docker.

use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Digest as _;

use super::exec::{self, Change, Read};
use super::gh::GitHub;
use super::record;
use super::state::private_dir;

/// GitHub's runner image, pinned.
pub const RUNNER_IMAGE: &str = "ghcr.io/actions/actions-runner:2.338.2@sha256:6d0b2d80d80f143f77dcb676e50920100bbb547e39e883454d57f45ab8c31300";
/// The `gh` the gate's workflow calls, and its release's sums.
pub const GH_VERSION: &str = "2.105.0";
const GH_SUMS: [(&str, &str); 2] = [
    (
        "amd64",
        "79e7ab5db738c48777b696e374f8b428f0647debfb424f44d2f426370407fe2f",
    ),
    (
        "arm64",
        "b1278c75107423d818f1937fd92cafc9e5e9b606631568f68d7fb816f5885a02",
    ),
];
/// The label that names the build file an image was built from, by its sum.
const BUILT_FROM: &str = "dev.tenir.onboard.dockerfile";
const LIMIT: Duration = Duration::from_secs(120);
const BUILD_LIMIT: Duration = Duration::from_secs(900);
const ONLINE_LIMIT: Duration = Duration::from_secs(180);

/// What the step made, kept in the state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Made {
    /// The container's name, and the runner's on GitHub.
    pub name: String,
    pub label: String,
    /// GitHub's ID of the runner, once it is online.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    /// The work folder, the same path inside the container and out.
    pub work: PathBuf,
}

/// The runner's name, and its container's.
pub fn name(cluster: &str) -> String {
    format!("tenir-{cluster}-runner")
}

/// The image's name for this release's pins.
pub fn image_tag() -> String {
    format!("tenir-onboard-runner:2.338.2-gh{GH_VERSION}")
}

/// The image's build file: GitHub's runner image, and `gh` checked by its
/// release's sum for the image's architecture.
pub fn dockerfile() -> String {
    let sums: String = GH_SUMS
        .iter()
        .map(|(arch, sum)| format!("    {arch}) sum={sum} ;; \\\n"))
        .collect();
    format!(
        "FROM {RUNNER_IMAGE}\n\
         USER root\n\
         RUN set -eu; \\\n  \
         arch=$(dpkg --print-architecture); \\\n  \
         case \"$arch\" in \\\n\
         {sums}    *) echo \"no gh for $arch\" >&2; exit 1 ;; \\\n  \
         esac; \\\n  \
         curl -fsSL -o /tmp/gh.tar.gz \"https://github.com/cli/cli/releases/download/v{GH_VERSION}/gh_{GH_VERSION}_linux_${{arch}}.tar.gz\"; \\\n  \
         echo \"$sum  /tmp/gh.tar.gz\" | sha256sum -c -; \\\n  \
         tar -xzf /tmp/gh.tar.gz -C /tmp; \\\n  \
         install \"/tmp/gh_{GH_VERSION}_linux_${{arch}}/bin/gh\" /usr/local/bin/gh; \\\n  \
         rm -rf /tmp/gh.tar.gz \"/tmp/gh_{GH_VERSION}_linux_${{arch}}\"\n\
         USER runner\n"
    )
}

fn sum(text: &str) -> String {
    sha2::Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Whether an image's labels, as `docker image inspect` prints them, say it
/// was built from this build file.
fn built_from(labels: &str, dockerfile: &str) -> bool {
    serde_json::from_str::<Value>(labels.trim())
        .ok()
        .and_then(|labels| labels[BUILT_FROM].as_str().map(|s| s == sum(dockerfile)))
        .unwrap_or(false)
}

/// The runner's image, built on this machine once for this release's pins.
/// Here alone, so that a pinned image that a release of Tenir publishes
/// replaces it in one place.
pub async fn image(context: Option<&str>, say: &dyn Fn(&str)) -> anyhow::Result<String> {
    let tag = image_tag();
    let file = dockerfile();
    let found = exec::run(
        &Read::DockerImage {
            context: context.map(str::to_owned),
            image: tag.clone(),
        },
        LIMIT,
    )
    .await?;
    if found.success && built_from(&found.stdout, &file) {
        return Ok(tag);
    }
    say(&format!(
        "Building the runner's image {tag} in Docker: GitHub's runner image and gh {GH_VERSION}, checked by its sum."
    ));
    exec::must(
        &Change::BuildImage {
            context: context.map(str::to_owned),
            tag: tag.clone(),
            label: format!("{BUILT_FROM}={}", sum(&file)),
            dockerfile: file,
        },
        BUILD_LIMIT,
    )
    .await?;
    Ok(tag)
}

/// A word for `sh`, quoted.
fn quoted(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// What the container runs: the job's HOME in the runner's `.env`; the
/// runner registered once, with the token that a file of the person's alone
/// holds and that it deletes; then the runner.
pub fn entrypoint(url: &str, name: &str, label: &str, work: &Path) -> String {
    let work = work.display().to_string();
    let token = quoted(&format!("{work}/.registration"));
    format!(
        "set -eu; cd /home/runner; \
         printf 'HOME=%s\\n' {home} > .env; \
         if [ ! -f .runner ]; then \
         token=$(cat {token}); rm -f {token}; \
         ./config.sh --unattended --replace --disableupdate --url {url} --token \"$token\" \
         --name {name} --labels {label} --work {jobs}; \
         fi; \
         exec ./run.sh",
        home = quoted(&format!("{work}/home")),
        url = quoted(url),
        name = quoted(name),
        label = quoted(label),
        jobs = quoted(&format!("{work}/_work")),
    )
}

pub struct Inputs<'a> {
    pub cluster: &'a str,
    pub record: &'a record::Made,
    /// The cluster's Docker network.
    pub network: &'a str,
    pub docker_context: Option<&'a str>,
    /// A folder of the person's alone that Docker's host can mount.
    pub work: &'a Path,
    /// GitHub's pages, where the runner registers.
    pub web: &'a str,
    pub say: &'a dyn Fn(&str),
}

/// The runner, started and registered, or found online.
pub async fn make(
    github: &GitHub,
    inputs: &Inputs<'_>,
    slot: &mut Option<Made>,
) -> anyhow::Result<String> {
    let repository = &inputs.record.repository;
    let context = inputs.docker_context.map(str::to_owned);
    let name = name(inputs.cluster);
    let label = inputs.record.runner_label.clone();
    let repo = github
        .expect(Method::GET, &format!("/repos/{repository}"), None, &[200])
        .await?;
    if repo["private"].as_bool() != Some(true) {
        anyhow::bail!(
            "{repository} is public: on kind, the gate's runner holds Docker's socket, and anyone may open a pull request on a public repository; make it private, then run tenir onboard again"
        );
    }
    let made = |id: Option<u64>| Made {
        name: name.clone(),
        label: label.clone(),
        id,
        work: inputs.work.to_path_buf(),
    };
    if let Some(found) = runner(github, repository, &name).await?
        && found["status"].as_str() == Some("online")
    {
        let id = found["id"].as_u64();
        *slot = Some(made(id));
        return Ok(format!(
            "{name}, runner {} with the label {label}, is online on {repository}",
            id.unwrap_or_default()
        ));
    }

    // A container of this name is replaced only if onboarding made it.
    let containers = super::docker::containers(inputs.docker_context)
        .await
        .map_err(|e| anyhow::anyhow!("listing Docker's containers: {e}"))?;
    let old = containers.iter().find(|c| c.name == name);
    if let Some(old) = old
        && old.onboard_cluster.as_deref() != Some(inputs.cluster)
    {
        anyhow::bail!(
            "a container named {name} is in Docker, and tenir onboard did not make it for {}: remove or rename it, then run tenir onboard again",
            inputs.cluster
        );
    }

    let image = image(inputs.docker_context, inputs.say).await?;
    let group = exec::must(
        &Change::SocketGroup {
            context: context.clone(),
            image: image.clone(),
        },
        LIMIT,
    )
    .await?;
    let group: u32 = group.stdout.trim().parse().map_err(|_| {
        anyhow::anyhow!(
            "the group of Docker's socket is not a number: {:?}",
            group.stdout.trim()
        )
    })?;

    for dir in [
        inputs.work.to_path_buf(),
        inputs.work.join("home"),
        inputs.work.join("_work"),
    ] {
        private_dir(&dir)?;
    }
    let token = github
        .expect(
            Method::POST,
            &format!("/repos/{repository}/actions/runners/registration-token"),
            None,
            &[201],
        )
        .await?;
    let file = inputs.work.join(".registration");
    let token = token["token"].as_str().unwrap_or_default();
    super::shown::hold("registration-token", token);
    write_private(&file, token)?;
    if old.is_some() {
        exec::must(
            &Change::Remove {
                context: context.clone(),
                name: name.clone(),
            },
            LIMIT,
        )
        .await?;
    }
    (inputs.say)(&format!(
        "Starting the runner {name} on the network {}, registered to {repository} alone.",
        inputs.network
    ));
    let url = format!("{}/{repository}", inputs.web.trim_end_matches('/'));
    let started = exec::must(
        &Change::StartRunner {
            context: context.clone(),
            name: name.clone(),
            cluster: inputs.cluster.to_owned(),
            network: inputs.network.to_owned(),
            socket_group: group,
            work: inputs.work.to_path_buf(),
            image,
            script: entrypoint(&url, &name, &label, inputs.work),
        },
        LIMIT,
    )
    .await;
    if let Err(e) = started {
        let _ = std::fs::remove_file(&file);
        return Err(e);
    }
    // Known before it is online, so that down removes it whatever happens.
    *slot = Some(made(None));

    let deadline = tokio::time::Instant::now() + ONLINE_LIMIT;
    let found = loop {
        if let Some(found) = runner(github, repository, &name).await?
            && found["status"].as_str() == Some("online")
        {
            break found;
        }
        if tokio::time::Instant::now() >= deadline {
            anyhow::bail!(
                "the runner {name} did not come online on {repository} within {} minutes: docker logs {name} says why",
                ONLINE_LIMIT.as_secs() / 60
            );
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    };
    let id = found["id"].as_u64();
    *slot = Some(made(id));
    Ok(format!(
        "{name}, runner {} with the label {label}, online on {repository}",
        id.unwrap_or_default()
    ))
}

/// A file only the person may read, written whole, in place of any before.
fn write_private(file: &Path, text: &str) -> anyhow::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let _ = std::fs::remove_file(file);
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(file)?;
    out.write_all(text.as_bytes())?;
    Ok(())
}

/// The record's runner of this name, as GitHub lists it.
async fn runner(github: &GitHub, repository: &str, name: &str) -> anyhow::Result<Option<Value>> {
    let runners = github
        .expect(
            Method::GET,
            &format!("/repos/{repository}/actions/runners?per_page=100"),
            None,
            &[200],
        )
        .await?;
    Ok(runners["runners"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| r["name"].as_str() == Some(name))
        .cloned())
}

/// How long a wait lasts at most, and how often it asks GitHub again.
#[derive(Debug, Clone, Copy)]
pub struct Patience {
    pub every: Duration,
    pub limit: Duration,
}

/// How long `down` waits for the job a busy runner runs: the gate's job on
/// a merge takes a few minutes.
pub const BUSY: Patience = Patience {
    every: Duration::from_secs(3),
    limit: Duration::from_secs(600),
};

/// How long a removal that GitHub refuses, since the runner runs a job, is
/// asked again: a job can start between the wait and the removal.
pub const REMOVAL: Patience = Patience {
    every: Duration::from_secs(5),
    limit: Duration::from_secs(120),
};

/// Waits while GitHub lists the runner busy with a job, saying once what it
/// waits for. `true` once the runner is not busy, or not listed; `false`
/// when it is still busy at the limit.
pub async fn idle(
    github: &GitHub,
    repository: &str,
    name: &str,
    patience: Patience,
    say: &dyn Fn(&str),
) -> anyhow::Result<bool> {
    let start = std::time::Instant::now();
    let mut told = false;
    loop {
        let busy = runner(github, repository, name)
            .await?
            .is_some_and(|r| r["busy"].as_bool() == Some(true));
        if !busy {
            return Ok(true);
        }
        if start.elapsed() >= patience.limit {
            return Ok(false);
        }
        if !told {
            say(&format!(
                "The gate's runner {name} is running a job on {repository}: waiting up to {} for it to end before removing the runner.",
                minutes(patience.limit)
            ));
            told = true;
        }
        tokio::time::sleep(patience.every).await;
    }
}

/// A limit in whole minutes, as said to the person.
pub fn minutes(limit: Duration) -> String {
    match limit.as_secs().div_ceil(60).max(1) {
        1 => "1 minute".to_owned(),
        n => format!("{n} minutes"),
    }
}

/// The runner removed from the record repository, if GitHub lists it.
pub async fn unregister(github: &GitHub, repository: &str, made: &Made) -> anyhow::Result<()> {
    unregister_within(github, repository, made, REMOVAL).await
}

/// The same, asking again while GitHub refuses since the runner runs a job,
/// until `patience`'s limit.
async fn unregister_within(
    github: &GitHub,
    repository: &str,
    made: &Made,
    patience: Patience,
) -> anyhow::Result<()> {
    let id = match made.id {
        Some(id) => Some(id),
        None => runner(github, repository, &made.name)
            .await?
            .and_then(|r| r["id"].as_u64()),
    };
    let Some(id) = id else {
        return Ok(());
    };
    let start = std::time::Instant::now();
    loop {
        let removed = github
            .call(
                Method::DELETE,
                &format!("/repos/{repository}/actions/runners/{id}"),
                None,
            )
            .await?;
        if matches!(removed.status, 204 | 404) {
            return Ok(());
        }
        let running =
            removed.status == 422 && removed.message().to_lowercase().contains("running a job");
        if running && start.elapsed() < patience.limit {
            tokio::time::sleep(patience.every).await;
            continue;
        }
        anyhow::bail!(
            "removing the runner {} from {repository}: GitHub answered {}: {}",
            made.name,
            removed.status,
            removed.message()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn made() -> Made {
        Made {
            name: "tenir-lab-runner".into(),
            label: "tenir-lab".into(),
            id: Some(42),
            work: PathBuf::from("/nowhere"),
        }
    }

    const QUICK: Patience = Patience {
        every: Duration::from_millis(10),
        limit: Duration::from_millis(60),
    };

    fn deletes(requests: &[wiremock::Request]) -> usize {
        requests
            .iter()
            .filter(|r| r.method.as_str() == "DELETE")
            .count()
    }

    #[tokio::test]
    async fn a_removal_refused_for_a_running_job_past_the_limit_fails_as_before() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/repos/alice/record/actions/runners/42"))
            .respond_with(ResponseTemplate::new(422).set_body_json(serde_json::json!({
                "message": "Runner tenir-lab-runner is currently running a job and cannot be deleted.",
            })))
            .mount(&server)
            .await;
        let github = GitHub::new(&server.uri(), "a-token").expect("a client");
        let error = unregister_within(&github, "alice/record", &made(), QUICK)
            .await
            .expect_err("refused to the end");
        assert_eq!(
            format!("{error:#}"),
            "removing the runner tenir-lab-runner from alice/record: GitHub answered 422: Runner tenir-lab-runner is currently running a job and cannot be deleted."
        );
        let requests = server.received_requests().await.expect("recorded");
        assert!(
            deletes(&requests) > 1,
            "asked again: {}",
            deletes(&requests)
        );
    }

    #[tokio::test]
    async fn a_removal_refused_for_another_reason_is_not_asked_again() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/repos/alice/record/actions/runners/42"))
            .respond_with(ResponseTemplate::new(422).set_body_json(serde_json::json!({
                "message": "Validation Failed",
            })))
            .mount(&server)
            .await;
        let github = GitHub::new(&server.uri(), "a-token").expect("a client");
        let error = unregister_within(&github, "alice/record", &made(), QUICK)
            .await
            .expect_err("refused");
        assert!(format!("{error:#}").contains("GitHub answered 422: Validation Failed"));
        let requests = server.received_requests().await.expect("recorded");
        assert_eq!(deletes(&requests), 1);
    }

    #[tokio::test]
    async fn a_runner_still_busy_at_the_limit_is_not_waited_for_longer() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/repos/alice/record/actions/runners"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "total_count": 1,
                "runners": [{ "id": 42, "name": "tenir-lab-runner", "status": "online", "busy": true }],
            })))
            .mount(&server)
            .await;
        let github = GitHub::new(&server.uri(), "a-token").expect("a client");
        let said = std::sync::Mutex::new(Vec::new());
        let idle = idle(
            &github,
            "alice/record",
            "tenir-lab-runner",
            QUICK,
            &|line| {
                said.lock().expect("said").push(line.to_owned());
            },
        )
        .await
        .expect("GitHub read");
        assert!(!idle);
        assert_eq!(
            *said.lock().expect("said"),
            [
                "The gate's runner tenir-lab-runner is running a job on alice/record: waiting up to 1 minute for it to end before removing the runner."
            ],
            "said once"
        );
    }

    #[test]
    fn the_image_is_github_s_runner_and_a_checked_gh() {
        let file = dockerfile();
        assert!(file.starts_with(&format!("FROM {RUNNER_IMAGE}\nUSER root\n")));
        for (arch, sum) in GH_SUMS {
            assert!(
                file.contains(&format!("    {arch}) sum={sum} ;; \\\n")),
                "{file}"
            );
        }
        assert!(file.contains("arch=$(dpkg --print-architecture)"), "{file}");
        assert!(
            file.contains("/v2.105.0/gh_2.105.0_linux_${arch}.tar.gz\""),
            "{file}"
        );
        assert!(file.contains("sha256sum -c -"), "{file}");
        assert!(file.ends_with("USER runner\n"), "{file}");
    }

    #[test]
    fn an_image_is_used_only_if_it_was_built_from_this_file() {
        let file = dockerfile();
        let labels = format!("{{\"{BUILT_FROM}\":\"{}\"}}\n", sum(&file));
        assert!(built_from(&labels, &file));
        assert!(!built_from(&labels, "FROM another\n"));
        assert!(!built_from("null\n", &file), "no labels");
        assert!(!built_from("{}\n", &file));
    }

    #[test]
    fn the_token_s_file_and_its_folder_are_the_person_s_alone() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::TempDir::new().expect("temp dir");
        let work = dir.path().join("runner");
        // A folder there already, open to others, is closed.
        std::fs::create_dir(&work).expect("folder");
        std::fs::set_permissions(&work, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        private_dir(&work).expect("private");
        let file = work.join(".registration");
        std::fs::write(&file, "a token of a run before").expect("old");
        write_private(&file, "AABF3JGZDX3P5PMEXLND6TS6FCWO6").expect("token");
        let mode = |p: &Path| std::fs::metadata(p).expect("there").permissions().mode() & 0o777;
        assert_eq!(mode(&work), 0o700);
        assert_eq!(mode(&file), 0o600);
        assert_eq!(
            std::fs::read_to_string(&file).expect("read"),
            "AABF3JGZDX3P5PMEXLND6TS6FCWO6"
        );
    }

    #[test]
    fn the_token_is_read_from_a_file_and_deleted() {
        let line = entrypoint(
            "https://github.com/alice/tenir-record",
            "tenir-lab-runner",
            "tenir-lab",
            Path::new("/w/it's"),
        );
        assert!(
            line.contains(
                r"token=$(cat '/w/it'\''s/.registration'); rm -f '/w/it'\''s/.registration';"
            ),
            "{line}"
        );
        assert!(
            line.contains(r"printf 'HOME=%s\n' '/w/it'\''s/home' > .env;"),
            "{line}"
        );
        assert!(
            line.contains("--url 'https://github.com/alice/tenir-record' --token \"$token\""),
            "{line}"
        );
        assert!(line.contains("--disableupdate"), "{line}");
        assert!(line.contains("--labels 'tenir-lab'"), "{line}");
        assert!(line.contains(r"--work '/w/it'\''s/_work'"), "{line}");
        assert!(
            line.contains("if [ ! -f .runner ]"),
            "registered once: {line}"
        );
        assert!(line.ends_with("exec ./run.sh"), "{line}");
    }
}
