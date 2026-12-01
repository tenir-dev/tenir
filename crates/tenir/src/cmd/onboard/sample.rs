// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The step `sample`: Tenir's sample agent echo, from the repository's own
//! fixture, built and pushed to the cluster's registry, then declared as the
//! first team's workload and accepted, in the person's name, as the
//! quickstart's steps 9 and 10 do by hand. The draft that `tenir accept`
//! commits is in Tenir's card, so accepting waits for the card first.

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context as _, anyhow};
use reqwest::Method;
use tenir_githost::github::{Acceptance, Accepted, Wait};
use tenir_record::Name;
use tenir_record::values::{Login, WorkloadRef};

use super::exec::{self, Change};
use super::gh::GitHub;

/// Tenir's sample agent, as the repository holds it.
pub const DOCKERFILE: &str = include_str!("../../../../../fixtures/agents/echo/Dockerfile");
pub const AGENT: &str = include_str!("../../../../../fixtures/agents/echo/agent");

/// The workload's name.
pub const NAME: &str = "echo";

/// The image's tag, as the quickstart gives it.
const TAG: &str = "1.0";

/// How long the image's build and its push may each take: the build pulls
/// its base image.
const BUILD_LIMIT: Duration = Duration::from_secs(15 * 60);

/// How long Tenir has to post its card: the keeper ticks every 30 seconds,
/// and on a cluster without a platform it reads the image alone.
pub const CARD_LIMIT: Duration = Duration::from_secs(20 * 60);

/// How long acceptance waits for the gate's verdict, as `tenir accept` does.
const ACCEPT_LIMIT: Duration = Duration::from_secs(20 * 60);

/// How often the card is looked for.
const EVERY: Duration = Duration::from_secs(5);

pub struct Inputs<'a> {
    /// GitHub's API.
    pub api: &'a str,
    /// The record repository, `owner/name`.
    pub record: &'a str,
    pub team: &'a str,
    /// The cluster's registry, as the charter names it.
    pub registry: &'a str,
    pub docker_context: Option<&'a str>,
    /// The folder of the Docker configuration that holds the registry's
    /// push credentials alone, from `--registry-auth`.
    pub push_config: Option<&'a Path>,
    /// The image's build folder.
    pub folder: &'a Path,
    /// The app tenir-verify, whose check alone is the gate's.
    pub verify_app: u64,
    pub say: &'a (dyn Fn(&str) + Sync),
}

/// Where the Docker context, or the current one, reaches the daemon.
async fn docker_host(context: Option<String>) -> anyhow::Result<String> {
    let read = exec::Read::DockerHost { context };
    let output = exec::run(&read, Duration::from_secs(30)).await?;
    let host = output.stdout.trim().to_owned();
    if !output.success || host.is_empty() {
        anyhow::bail!(
            "{} named no daemon to push with: {}",
            read.shown(),
            output.error_lines()
        );
    }
    Ok(host)
}

/// The image the sample is pushed as.
pub fn image(registry: &str) -> String {
    format!("{}/{NAME}:{TAG}", registry.trim_end_matches('/'))
}

/// Builds, pushes, declares and accepts echo, each part once: a run again
/// goes on from the declaration it finds open, and the task is accepted once
/// the record's main holds its file.
pub async fn make(inputs: &Inputs<'_>) -> anyhow::Result<String> {
    let say = inputs.say;
    let sign_in = crate::cmd::login::identity().await?;
    let login = Login::parse(&sign_in.login).map_err(|e| anyhow!("the sign-in's login: {e}"))?;
    let team = Name::new(inputs.team).map_err(|e| anyhow!("the team {}: {e}", inputs.team))?;
    let name = Name::new(NAME).map_err(|e| anyhow!("{NAME}: {e}"))?;
    let workload = WorkloadRef::parse(&format!("{team}/{name}")).map_err(|e| anyhow!("{e}"))?;
    let (owner, repo) = inputs
        .record
        .split_once('/')
        .with_context(|| format!("{:?} is not owner/name", inputs.record))?;
    let host = tenir_api::host::GitHub::new(inputs.api, inputs.record, &sign_in.token)?;
    let github = GitHub::new(inputs.api, &sign_in.token)?;
    let branch = format!("declare/{team}/{name}");
    let path = format!("workloads/{team}/{name}/workload.yaml");
    // Accepted is what the record's main holds: a declaration that merged
    // and was reverted since, or a main reset to its base, is declared again.
    if host.read(&path).await?.is_some() {
        return Ok(format!(
            "{workload} is accepted already: {path} is on the main branch of {}",
            inputs.record
        ));
    }
    let found = github
        .expect(
            Method::GET,
            &format!(
                "/repos/{}/pulls?state=all&head={owner}:{branch}&per_page=100",
                inputs.record
            ),
            None,
            &[200],
        )
        .await?;
    let found = found.as_array().cloned().unwrap_or_default();
    let record = host.record().await?;
    let number = match found.iter().find(|p| p["state"] == "open") {
        Some(open) => {
            let number = open["number"].as_u64().unwrap_or_default();
            say(&format!(
                "the declaration of {workload} is open: pull request #{number}"
            ));
            number
        }
        None => {
            leftover(&github, inputs.record, &branch, &found).await?;
            let image = image(inputs.registry);
            folder(inputs.folder)?;
            say(&format!(
                "building the sample agent echo as {image}, and pushing it"
            ));
            let context = inputs.docker_context.map(str::to_owned);
            exec::must(
                &Change::BuildFolder {
                    context: context.clone(),
                    tag: image.clone(),
                    folder: inputs.folder.to_owned(),
                },
                BUILD_LIMIT,
            )
            .await?;
            // The push reads the registry's credentials from Tenir's file
            // alone, never from the person's Docker configuration and its
            // helpers: the daemon is reached where the context points.
            let daemon = match inputs.push_config {
                Some(_) => Some(docker_host(context.clone()).await?),
                None => None,
            };
            exec::must(
                &Change::Push {
                    context,
                    tag: image.clone(),
                    config: inputs.push_config.map(Path::to_owned),
                    host: daemon,
                },
                BUILD_LIMIT,
            )
            .await?;
            let change = tenir_api::actions::declare(&record, &login, &image, &team, &name)?;
            let opened = host
                .open(&change)
                .await
                .with_context(|| format!("declaring {workload}"))?;
            say(&format!(
                "declared {workload} in your name: pull request #{} {}",
                opened.number,
                opened.url.unwrap_or_default()
            ));
            opened.number
        }
    };
    tenir_api::actions::accept(&record, &login, &workload)?;
    let charter = tenir_api::actions::charter(&record)?;
    let bot = charter.bot.to_string();
    card(&github, inputs.record, number, &bot, say).await?;
    let authors: Vec<String> = charter
        .people
        .teams
        .get(&team)
        .map(|members| members.iter().map(ToString::to_string).collect())
        .unwrap_or_default();
    let acceptance = Acceptance {
        path: &path,
        bot: &bot,
        branch: &branch,
        number: Some(number),
        authors: &authors,
        check: super::pulls::CHECK,
        check_app: Some(inputs.verify_app),
    };
    let accepted = tenir_githost::github::accept_as_person_waiting(
        inputs.api,
        owner,
        repo,
        &sign_in.token,
        &acceptance,
        &Wait {
            workflow: "tenir-verify.yml",
            within: ACCEPT_LIMIT,
            every: Duration::from_secs(5),
            say,
        },
    )
    .await
    .with_context(|| format!("accepting {workload}"))?;
    match accepted {
        Accepted::Merged(number) => Ok(format!(
            "{workload} declared and accepted in your name: pull request #{number} merged"
        )),
        Accepted::Failed { number, report } => anyhow::bail!(
            "{workload} is not accepted: the gate failed pull request #{number}, which stays open and approved.\n\n{report}"
        ),
    }
}

/// Deletes the declaration's branch when it is left from pull requests that
/// all merged or closed, and still at the head of one of them, so that the
/// declaration opens anew. A branch of that name that no such pull request
/// came from, or that moved since, holds work that is not onboarding's to
/// delete.
async fn leftover(
    github: &GitHub,
    record: &str,
    branch: &str,
    pulls: &[serde_json::Value],
) -> anyhow::Result<()> {
    let at = format!("/repos/{record}/git/ref/heads/{branch}");
    let found = github.call(Method::GET, &at, None).await?;
    match found.status {
        404 => return Ok(()),
        200 => {}
        status => anyhow::bail!("GET {at}: GitHub answered {status}: {}", found.message()),
    }
    if pulls.is_empty() {
        anyhow::bail!(
            "{record} has a branch {branch} already, from no pull request: rename or delete it, then run tenir onboard again"
        );
    }
    let head = found.body["object"]["sha"].as_str().unwrap_or_default();
    if !pulls
        .iter()
        .any(|p| p["head"]["sha"].as_str() == Some(head))
    {
        anyhow::bail!(
            "{record} has a branch {branch} already, which holds commits that no pull request has: rename or delete it, then run tenir onboard again"
        );
    }
    github
        .expect(
            Method::DELETE,
            &format!("/repos/{record}/git/refs/heads/{branch}"),
            None,
            &[204],
        )
        .await?;
    Ok(())
}

/// The image's build folder: the fixture's build file and agent.
fn folder(dir: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let dockerfile = dir.join("Dockerfile");
    std::fs::write(&dockerfile, DOCKERFILE)
        .with_context(|| format!("writing {}", dockerfile.display()))?;
    let agent = dir.join("agent");
    std::fs::write(&agent, AGENT).with_context(|| format!("writing {}", agent.display()))?;
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755))
        .with_context(|| format!("making {} runnable", agent.display()))?;
    Ok(())
}

/// Waits for Tenir's card on the declaration, the latest comment of the
/// charter's bot that holds a draft, as `tenir accept` reads it.
async fn card(
    github: &GitHub,
    record: &str,
    number: u64,
    bot: &str,
    say: &(dyn Fn(&str) + Sync),
) -> anyhow::Result<()> {
    let started = Instant::now();
    let mut told = false;
    loop {
        let mut comments = Vec::new();
        for page in 1..=10 {
            let found = github
                .expect(
                    Method::GET,
                    &format!("/repos/{record}/issues/{number}/comments?per_page=100&page={page}"),
                    None,
                    &[200],
                )
                .await?;
            let found = found.as_array().cloned().unwrap_or_default();
            let full = found.len() == 100;
            comments.extend(found);
            if !full {
                break;
            }
        }
        let carded = comments.iter().any(|c| {
            c["user"]["login"]
                .as_str()
                .is_some_and(|login| login.eq_ignore_ascii_case(bot))
                && c["body"].as_str().is_some_and(|body| {
                    tenir_githost::drafted::is_card(body)
                        && tenir_githost::drafted::Draft::read(body).is_some()
                })
        });
        if carded {
            say(&format!("Tenir's card is on pull request #{number}"));
            return Ok(());
        }
        if started.elapsed() > CARD_LIMIT {
            anyhow::bail!(
                "Tenir posted no card on pull request #{number} in {} minutes: is the keeper running? Its log says why",
                CARD_LIMIT.as_secs() / 60
            );
        }
        if !told {
            say(&format!(
                "waiting for Tenir's card on pull request #{number}, which holds the draft that is accepted"
            ));
            told = true;
        }
        tokio::time::sleep(EVERY).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sample_is_the_repository_s_echo_tagged_as_the_quickstart_does() {
        assert!(DOCKERFILE.contains("COPY --chmod=0755 agent /usr/local/bin/agent"));
        assert!(AGENT.starts_with("#!"));
        assert_eq!(image("localhost:5001/lab"), "localhost:5001/lab/echo:1.0");
        assert_eq!(
            image("ghcr.io/acme/agents/"),
            "ghcr.io/acme/agents/echo:1.0"
        );
    }

    #[test]
    fn the_build_folder_holds_the_build_file_and_a_runnable_agent() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::TempDir::new().expect("temp dir");
        let at = dir.path().join("echo");
        folder(&at).expect("folder");
        folder(&at).expect("a second time, over the first");
        assert_eq!(
            std::fs::read_to_string(at.join("Dockerfile")).expect("Dockerfile"),
            DOCKERFILE
        );
        assert_eq!(
            std::fs::read_to_string(at.join("agent")).expect("agent"),
            AGENT
        );
        let mode = std::fs::metadata(at.join("agent"))
            .expect("agent")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);
    }
}
