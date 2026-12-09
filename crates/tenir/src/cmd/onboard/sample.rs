// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The step `sample`: Tenir's sample agent echo, from the repository's own
//! fixture, made and pushed to the registry Tenir pushes wrapped images to,
//! then declared as the first team's workload and accepted, in the person's
//! name, as the quickstart's steps 9 and 10 do by hand. Tenir makes the image
//! itself, as the fixture's build file says, so no builder is needed, and it
//! makes it on the cluster: a Job of Tenir's own image pushes with the push
//! Secret the person made, so no credential leaves the cluster. The draft that `tenir accept`
//! commits is in Tenir's card, so accepting waits for the card first.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context as _, anyhow};
use reqwest::Method;
use tenir_githost::github::{Acceptance, Accepted, Wait};
use tenir_oci::append::{self, Append, AppendError, File};
use tenir_oci::{Access, CredentialSource, Endpoint, WrapError};
use tenir_record::Name;
use tenir_record::values::{Login, WorkloadRef};

use super::gh::GitHub;

/// Tenir's sample agent, as the repository holds it: the build file, which
/// the image is made by, and the file it copies.
pub const DOCKERFILE: &str = include_str!("../../../../../fixtures/agents/echo/Dockerfile");
pub const AGENT: &str = include_str!("../../../../../fixtures/agents/echo/agent");

/// The workload's name.
pub const NAME: &str = "echo";

/// The image's tag, as the quickstart gives it.
const TAG: &str = "1.0";

/// The mode the agent's file has in the repository, which `COPY` keeps.
const MODE: u32 = 0o755;

/// How long the image may take: its base image is read, and both are pushed.
const IMAGE_LIMIT: Duration = Duration::from_secs(15 * 60);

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
    /// The registry Tenir pushes wrapped images to, as the charter names it.
    pub registry: &'a str,
    /// The cluster's context, and the kubeconfig that holds it.
    pub context: &'a str,
    pub kubeconfig: Option<&'a Path>,
    /// Tenir's own image, as the keeper runs it: the Job that makes the
    /// sample runs it too.
    pub tenir_image: &'a str,
    /// The Secret the Job pushes with, and the one kubelet pulls Tenir's
    /// image with, when the charter names one.
    pub push_secret: &'a str,
    pub pull_secret: Option<&'a str>,
    /// Where a registry is reached when not at its own name.
    pub endpoints: &'a [Endpoint],
    /// The app tenir-verify, whose check alone is the gate's.
    pub verify_app: u64,
    pub say: &'a (dyn Fn(&str) + Sync),
}

/// The image the sample is pushed as.
pub fn image(registry: &str) -> String {
    format!("{}/{NAME}:{TAG}", registry.trim_end_matches('/'))
}

/// The architecture the sample is made for: the one of the cluster's nodes.
fn architecture<'a>(context: &str, architectures: &'a BTreeSet<String>) -> anyhow::Result<&'a str> {
    let found: Vec<&str> = architectures.iter().map(String::as_str).collect();
    match found[..] {
        [one] => Ok(one),
        [] => anyhow::bail!(
            "the cluster's nodes, read through {context}, report no architecture, so the sample agent cannot be made for them: check with kubectl --context {context} get nodes that a node is there, then run tenir onboard again"
        ),
        _ => anyhow::bail!(
            "the cluster's nodes, read through {context}, are of {} architectures, {}, and Tenir runs agents on one per cluster: leave nodes of one architecture on the cluster, then run tenir onboard again, or onboard another cluster",
            found.len(),
            found.join(" and ")
        ),
    }
}

/// What a build file says, of the few instructions the sample's has.
#[derive(Debug, PartialEq, Eq)]
struct Recipe {
    /// `FROM`: the base image, pinned by digest.
    base: String,
    /// `COPY`: the one file, and its path in the image.
    file: (String, String),
    labels: Vec<(String, String)>,
    entrypoint: Vec<String>,
}

impl Recipe {
    /// Reads a build file of `FROM`, one `COPY`, `LABEL`s and `ENTRYPOINT`,
    /// each on its own line. Anything else is refused: the image would not
    /// be what the file says.
    fn parse(text: &str) -> anyhow::Result<Self> {
        let mut base = None;
        let mut file = None;
        let mut labels = Vec::new();
        let mut entrypoint = None;
        for line in text.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let read = || -> Option<()> {
                let (instruction, rest) = line.split_once(' ')?;
                let words: Vec<&str> = rest.split(' ').collect();
                match (instruction, &words[..]) {
                    ("FROM", [image]) if base.is_none() && image.contains("@sha256:") => {
                        base = Some((*image).to_owned());
                    }
                    ("COPY", [from, to])
                        if base.is_some()
                            && file.is_none()
                            && entrypoint.is_none()
                            && !from.starts_with("--")
                            && to.starts_with('/')
                            && !to.ends_with('/') =>
                    {
                        file = Some(((*from).to_owned(), (*to).to_owned()));
                    }
                    ("LABEL", _) if file.is_some() && entrypoint.is_none() => {
                        labels.push(label(rest)?);
                    }
                    ("ENTRYPOINT", _) if file.is_some() && entrypoint.is_none() => {
                        entrypoint = Some(serde_json::from_str(rest).ok()?);
                    }
                    _ => return None,
                }
                Some(())
            }();
            if read.is_none() {
                anyhow::bail!("the sample's build file has a line Tenir cannot make: {line}");
            }
        }
        Ok(Self {
            base: base.context("the sample's build file has no FROM with a digest")?,
            file: file.context("the sample's build file has no COPY")?,
            labels,
            entrypoint: entrypoint.context("the sample's build file has no ENTRYPOINT")?,
        })
    }
}

/// One `key='value'` or `key="value"`, with nothing in it that a builder
/// would change: no escape, and no variable.
fn label(text: &str) -> Option<(String, String)> {
    let (key, value) = text.split_once('=')?;
    let quote = value.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
    let value = value.strip_prefix(quote)?.strip_suffix(quote)?;
    let plain = !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        && !value.contains([quote, '\\'])
        && (quote == '\'' || !value.contains('$'));
    plain.then(|| (key.to_owned(), value.to_owned()))
}

/// Makes the sample's image as its build file says and pushes it to
/// `image`, with `credentials`: what the Job of [`job`] runs, through
/// `tenir sample-image`.
pub async fn append_here(
    image: &str,
    architecture: &str,
    credentials: &CredentialSource,
    endpoints: &[Endpoint],
) -> anyhow::Result<tenir_oci::Appended> {
    let recipe = Recipe::parse(DOCKERFILE)?;
    let (from, path) = &recipe.file;
    if from != "agent" {
        anyhow::bail!("the sample's build file copies {from}, and the sample has the file agent");
    }
    let wanted = Append {
        base: &recipe.base,
        to: image,
        architecture,
        file: File {
            from,
            path,
            mode: MODE,
            contents: AGENT.as_bytes(),
        },
        labels: &recipe.labels,
        entrypoint: &recipe.entrypoint,
        credentials,
        endpoints,
    };
    match tokio::time::timeout(IMAGE_LIMIT, append::append(&wanted)).await {
        Err(_) => anyhow::bail!(
            "{image} was not made and pushed within {} minutes",
            IMAGE_LIMIT.as_secs() / 60
        ),
        Ok(Ok(made)) => Ok(made),
        Ok(Err(AppendError::Base(WrapError::NoPlatform {
            wanted, mut found, ..
        }))) => {
            // An index lists an architecture once for each of its variants.
            found.dedup();
            anyhow::bail!(
                "the sample agent's base image, {}, has no image for linux/{wanted}, the architecture of the cluster's nodes; it has {}: onboard a cluster whose nodes are of one of those",
                recipe.base,
                found.join(", ")
            )
        }
        Ok(Err(
            error @ AppendError::Unwritable {
                access: Access::Denied { .. },
                ..
            },
        )) => Err(anyhow::Error::new(error).context(
            "the sample agent was not pushed: the push Secret must hold credentials that may push to the registry",
        )),
        Ok(Err(error)) => Err(anyhow::Error::new(error).context("making the sample agent's image")),
    }
}

/// Where the Job mounts the push Secret.
const CREDENTIAL_DIR: &str = "/var/run/tenir/registry";
/// Tenir's image runs as this user.
const TENIR_USER: i64 = 10001;

/// The Job that makes the sample on the cluster, in Tenir's namespace, as
/// the keeper's wrap Jobs are made: Tenir's own image, the push Secret
/// mounted as a Docker configuration, and no service account token.
fn job(inputs: &Inputs<'_>, namespace: &str, image: &str, architecture: &str) -> serde_json::Value {
    let mut args = vec![
        "sample-image".to_owned(),
        "--to".to_owned(),
        image.to_owned(),
        "--arch".to_owned(),
        architecture.to_owned(),
        "--registry-config".to_owned(),
        format!("{CREDENTIAL_DIR}/config.json"),
    ];
    for endpoint in inputs.endpoints {
        args.push("--endpoint".to_owned());
        args.push(endpoint.to_string());
    }
    let labels = serde_json::json!({
        "app.kubernetes.io/managed-by": "tenir",
        "tenir.dev/job": "sample",
    });
    let mut job = serde_json::json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": { "generateName": "tenir-sample-", "namespace": namespace, "labels": labels },
        "spec": {
            "backoffLimit": 0,
            "activeDeadlineSeconds": IMAGE_LIMIT.as_secs(),
            "ttlSecondsAfterFinished": 3600,
            "template": {
                "metadata": { "labels": labels },
                "spec": {
                    "restartPolicy": "Never",
                    "automountServiceAccountToken": false,
                    "enableServiceLinks": false,
                    "securityContext": {
                        "runAsNonRoot": true,
                        "runAsUser": TENIR_USER,
                        "runAsGroup": TENIR_USER,
                        "fsGroup": TENIR_USER,
                        "seccompProfile": { "type": "RuntimeDefault" },
                    },
                    "containers": [{
                        "name": "sample",
                        "image": inputs.tenir_image,
                        "args": args,
                        "resources": {
                            "requests": { "cpu": "100m", "memory": "128Mi" },
                            "limits": { "memory": "512Mi" },
                        },
                        "securityContext": {
                            "allowPrivilegeEscalation": false,
                            "readOnlyRootFilesystem": true,
                            "capabilities": { "drop": ["ALL"] },
                        },
                        "volumeMounts": [{ "name": "registry", "mountPath": CREDENTIAL_DIR, "readOnly": true }],
                    }],
                    "volumes": [{
                        "name": "registry",
                        "secret": {
                            "secretName": inputs.push_secret,
                            "items": [{ "key": ".dockerconfigjson", "path": "config.json" }],
                            "defaultMode": 0o440,
                        },
                    }],
                },
            },
        },
    });
    if let Some(pull) = inputs.pull_secret {
        job["spec"]["template"]["spec"]["imagePullSecrets"] = serde_json::json!([{ "name": pull }]);
    }
    job
}

/// The line `tenir sample-image` prints once the image is pushed.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Pushed {
    pub image: String,
    pub base: String,
}

/// Makes the sample's image on the cluster, through the person's context:
/// a Job pushes it with the push Secret, and its log says what it pushed.
/// The Job is deleted once it ended, its pod with it.
async fn push(inputs: &Inputs<'_>, image: &str, architecture: &str) -> anyhow::Result<()> {
    use k8s_openapi::api::batch::v1::Job;
    use k8s_openapi::api::core::v1::Pod;
    use kube::api::{Api, DeleteParams, ListParams, LogParams, PostParams};

    let namespace = crate::cmd::registry_secrets::namespace();
    let (client, _) = crate::cmd::apply::client(inputs.kubeconfig, inputs.context).await?;
    let jobs: Api<Job> = Api::namespaced(client.clone(), &namespace);
    let pods: Api<Pod> = Api::namespaced(client, &namespace);
    let wanted: Job = serde_json::from_value(job(inputs, &namespace, image, architecture))
        .context("the sample's Job")?;
    let made = jobs
        .create(&PostParams::default(), &wanted)
        .await
        .with_context(|| format!("starting the Job that makes the sample in {namespace}"))?;
    let name = made.metadata.name.clone().unwrap_or_default();
    (inputs.say)(&format!(
        "the Job {name} in {namespace} makes it with Tenir's image and pushes it with the Secret {}",
        inputs.push_secret
    ));
    let start = Instant::now();
    let ended = loop {
        let job = jobs.get(&name).await?;
        let status = job.status.unwrap_or_default();
        if status.succeeded.unwrap_or(0) > 0 {
            break true;
        }
        if status.failed.unwrap_or(0) > 0 {
            break false;
        }
        if start.elapsed() > IMAGE_LIMIT + EVERY * 12 {
            break false;
        }
        tokio::time::sleep(EVERY).await;
    };
    let listed = pods
        .list(&ListParams::default().labels(&format!("job-name={name}")))
        .await?;
    let mut log = String::new();
    for pod in &listed.items {
        if let Some(pod) = &pod.metadata.name {
            log = pods
                .logs(pod, &LogParams::default())
                .await
                .unwrap_or_default();
        }
    }
    let _ = jobs.delete(&name, &DeleteParams::background()).await;
    let pushed = log
        .lines()
        .rev()
        .find_map(|line| serde_json::from_str::<Pushed>(line).ok());
    match (ended, pushed) {
        (true, Some(pushed)) => {
            (inputs.say)(&format!("pushed {}, on {}", pushed.image, pushed.base));
            Ok(())
        }
        _ => {
            let last: Vec<&str> = log.lines().rev().take(5).collect();
            let last: Vec<&str> = last.into_iter().rev().collect();
            anyhow::bail!(
                "the Job {name} in {namespace} did not make and push the sample{}: run tenir onboard again once it can, such as when the Secret {} may push to {}",
                if last.is_empty() {
                    String::new()
                } else {
                    format!(", and its log ends: {}", last.join(" / "))
                },
                inputs.push_secret,
                inputs.registry
            )
        }
    }
}

/// Makes, pushes, declares and accepts echo, each part once: a run again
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
    let github = GitHub::signed_in(inputs.api, &sign_in).await?;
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
            let architectures =
                super::cluster::architectures(inputs.kubeconfig, inputs.context).await?;
            let architecture = architecture(inputs.context, &architectures)?;
            let image = image(inputs.registry);
            say(&format!(
                "making the sample agent echo as {image} for linux/{architecture}, the cluster's nodes, and pushing it"
            ));
            push(inputs, &image, architecture).await?;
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
    // The wait below is long, and the build before it can have been too.
    let sign_in = crate::cmd::login::identity().await?;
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
        assert!(AGENT.starts_with("#!"));
        assert_eq!(image("localhost:5001/lab"), "localhost:5001/lab/echo:1.0");
        assert_eq!(
            image("ghcr.io/acme/agents/"),
            "ghcr.io/acme/agents/echo:1.0"
        );
    }

    /// A Docker without BuildKit refuses `--chmod`.
    #[test]
    fn the_agents_build_files_ask_for_no_buildkit_and_their_agents_are_executable() {
        use std::os::unix::fs::PermissionsExt as _;
        let agents = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/agents");
        for name in ["echo", "chat"] {
            let file = std::fs::read_to_string(agents.join(name).join("Dockerfile"))
                .expect("the build file");
            assert!(
                file.lines().any(|l| l == "COPY agent /usr/local/bin/agent"),
                "{name}: {file}"
            );
            for only in ["--chmod", "--mount", "--link", "<<"] {
                assert!(!file.contains(only), "{name}: {only}");
            }
            let mode = std::fs::metadata(agents.join(name).join("agent"))
                .expect("the agent")
                .permissions()
                .mode();
            assert_eq!(mode & 0o111, 0o111, "{name}: {mode:o}");
        }
    }

    #[test]
    fn the_sample_is_made_for_the_one_architecture_of_the_nodes() {
        let of = |names: &[&str]| {
            let names = names.iter().map(|n| (*n).to_owned()).collect();
            architecture("gke-lab", &names).map(str::to_owned)
        };
        assert_eq!(of(&["amd64"]).expect("amd64"), "amd64");
        assert_eq!(of(&["arm64"]).expect("arm64"), "arm64");
        let none = of(&[]).expect_err("no architecture").to_string();
        assert!(none.contains("report no architecture"), "{none}");
        let two = of(&["arm64", "amd64"]).expect_err("two").to_string();
        assert!(two.contains("2 architectures, amd64 and arm64"), "{two}");
    }

    /// What the build file says, word for word.
    #[test]
    fn the_sample_s_build_file_is_read_whole() {
        let recipe = Recipe::parse(DOCKERFILE).expect("the build file");
        let pair = |key: &str, value: &str| (key.to_owned(), value.to_owned());
        assert_eq!(
            recipe,
            Recipe {
                base: "alpine:3.22@sha256:49340b346798875b5592e5d420241f2f9cfba5f47e62ebb1446a1b34734e898f".to_owned(),
                file: pair("agent", "/usr/local/bin/agent"),
                labels: vec![
                    pair(
                        "dev.tenir.scenario.says-its-goal",
                        r#"{ goal: "Write the release notes", check: { output: "^The goal was: Write the release notes$" } }"#,
                    ),
                    pair("dev.tenir.pass", "2 of 2"),
                ],
                entrypoint: vec!["/usr/local/bin/agent".to_owned()],
            }
        );
        // The mode the image's file gets is the one COPY keeps.
        use std::os::unix::fs::PermissionsExt as _;
        let agent = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/agents/echo/agent");
        let mode = std::fs::metadata(agent)
            .expect("the agent")
            .permissions()
            .mode();
        assert_eq!(mode & 0o111, MODE & 0o111, "{mode:o}");
    }

    #[test]
    fn a_build_file_that_says_more_than_tenir_makes_is_refused() {
        let with = |line: &str| {
            let file = DOCKERFILE.replace("\nENTRYPOINT", &format!("\n{line}\nENTRYPOINT"));
            assert!(file.contains(line) || line.is_empty(), "{file}");
            Recipe::parse(&file)
        };
        with("").expect("the build file as it is");
        for line in [
            "RUN apk add curl",
            "ENV A=b",
            "USER 1000",
            "WORKDIR /work",
            "CMD [\"/bin/sh\"]",
            "COPY other /other",
            "COPY --chmod=0755 agent /agent",
            "FROM alpine:3.22",
            "LABEL a=b",
            "LABEL a=\"$b\"",
            "LABEL a=\"b\" c=\"d\"",
            "LABEL a=\"b\\",
            "ADD agent /agent",
        ] {
            let error = with(line).expect_err(line).to_string();
            assert!(
                error.contains("a line Tenir cannot make"),
                "{line}: {error}"
            );
        }
        for (gone, why) in [
            ("ENTRYPOINT", "no ENTRYPOINT"),
            ("COPY agent", "cannot make"),
            ("FROM", "cannot make"),
        ] {
            let file: Vec<&str> = DOCKERFILE
                .lines()
                .filter(|l| !l.starts_with(gone))
                .collect();
            let error = Recipe::parse(&file.join("\n")).expect_err(gone).to_string();
            assert!(error.contains(why), "{gone}: {error}");
        }
        let untied = DOCKERFILE.replace(
            &DOCKERFILE[DOCKERFILE.find("@sha256").expect("@")..][..72],
            "",
        );
        assert!(Recipe::parse(&untied).is_err(), "{untied}");
    }
}
