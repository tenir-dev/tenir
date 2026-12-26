// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The step `gate`: what the gate guide's steps 2, 3, 6 and 7 do by hand on
//! the record repository, then its step 8. The `tenir-verify` app's IDs as
//! the repository's variables; the environment `tenir-verify`, which only
//! the default branch may use, with the app's key as its secret, which `gh`
//! seals for the environment as the guide does, from the key's file;
//! workflows with a read-only token that cannot approve; and the ruleset
//! `tenir-gate`, which requires `tenir/verify` from that app alone, where
//! the owner's plan allows a ruleset on a private repository. Where it does
//! not, as on a free personal account, there is no ruleset, and the keeper
//! enforces the gate: it lets nothing that did not pass reach the cluster.
//! Then a pull request that changes only the README shows that the check
//! comes from the app, on GitHub's runners, and passes. The ruleset is made
//! after the app is installed on the record, since GitHub accepts only an
//! app installed there.

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tenir_githost::gate_run::{self, GateRun};

use super::exec::{self, Change};
use super::gh::GitHub;
use super::record;
use super::state::App;

/// How long the test pull request's check is waited for.
const CHECK_LIMIT: Duration = Duration::from_secs(15 * 60);
/// The branch of the test pull request.
pub const TRY_BRANCH: &str = "tenir-onboard-check";
/// The environment that holds the key, and the key's secret.
pub const ENVIRONMENT: &str = "tenir-verify";
/// The gate's workflow, as `tenir init` writes it.
const WORKFLOW: &str = ".github/workflows/tenir-verify.yml";
pub const KEY_SECRET: &str = "TENIR_VERIFY_PRIVATE_KEY";
/// The record's variable that names the repository of Tenir's image to the
/// gate's workflow.
const IMAGE_VARIABLE: &str = "TENIR_IMAGE_REPOSITORY";
/// The step of the gate's workflow that pulls Tenir's image.
const IMAGE_STEP: &str = "The Tenir image";

/// The gate's workflow could not pull Tenir's image, which the person's
/// registry does not hold: the step `images` copies it again.
#[derive(Debug)]
pub struct ImageMissing {
    pub image: String,
    pub run: String,
}

impl std::fmt::Display for ImageMissing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Tenir's image {} is not there yet, so the gate's workflow run {} could not pull it and posted no tenir/verify. Copy it there, such as with tenir copy-images, then run tenir onboard again: it checks the image first, then tries the gate again",
            self.image, self.run
        )
    }
}

impl std::error::Error for ImageMissing {}

/// What the step made, kept in the state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Made {
    /// The ruleset `tenir-gate`, or `None` where the owner's plan allows
    /// none and the keeper alone enforces the gate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ruleset: Option<u64>,
    /// The test pull request, closed once its check is posted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_with: Option<u64>,
    /// The repository of Tenir's image the gate's workflow was told, in the
    /// record's variable `TENIR_IMAGE_REPOSITORY`. Unknown for a gate set up
    /// before onboarding kept it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_repository: Option<String>,
}

/// The ruleset of the gate guide's step 7, for the app's ID.
pub fn ruleset(app_id: u64) -> Value {
    json!({
        "name": "tenir-gate", "target": "branch", "enforcement": "active",
        "conditions": { "ref_name": { "include": ["~DEFAULT_BRANCH"], "exclude": [] } },
        "bypass_actors": [],
        "rules": [
            { "type": "deletion" },
            { "type": "non_fast_forward" },
            { "type": "pull_request", "parameters": {
                "required_approving_review_count": 0, "dismiss_stale_reviews_on_push": false,
                "require_code_owner_review": false, "require_last_push_approval": false,
                "required_review_thread_resolution": false } },
            { "type": "required_status_checks", "parameters": {
                "strict_required_status_checks_policy": false,
                "required_status_checks": [ { "context": "tenir/verify", "integration_id": app_id } ] } },
        ],
    })
}

/// A variable of the repository, made or changed.
async fn variable(
    github: &GitHub<'_>,
    repository: &str,
    name: &str,
    value: &str,
) -> anyhow::Result<()> {
    let body = json!({ "name": name, "value": value });
    let made = github
        .call(
            Method::POST,
            &format!("/repos/{repository}/actions/variables"),
            Some(&body),
        )
        .await?;
    match made.status {
        201 => Ok(()),
        409 | 422 => {
            github
                .expect(
                    Method::PATCH,
                    &format!("/repos/{repository}/actions/variables/{name}"),
                    Some(&body),
                    &[204],
                )
                .await?;
            Ok(())
        }
        status => anyhow::bail!(
            "POST /repos/{repository}/actions/variables: GitHub answered {status}: {}",
            made.message()
        ),
    }
}

/// The gate's workflow told again which repository Tenir's image comes
/// from, when it was told another one, or onboarding did not keep which: the
/// gate judges with the image the cluster runs.
pub async fn name_image_repository(
    github: &GitHub<'_>,
    record: &record::Made,
    image_repository: &str,
    made: &mut Made,
) -> anyhow::Result<()> {
    variable(github, &record.repository, IMAGE_VARIABLE, image_repository).await?;
    made.image_repository = Some(image_repository.to_owned());
    Ok(())
}

pub struct Inputs<'a> {
    pub record: &'a record::Made,
    pub verify: &'a App,
    /// The repository the gate's workflow pulls Tenir's image from.
    pub image_repository: &'a str,
    /// The registry Tenir pushes wrapped images to, which the gate reads
    /// the declared images from; `None` where nothing is wrapped.
    pub registry: Option<&'a str>,
    pub say: &'a (dyn Fn(&str) + Sync),
}

/// The gate set up on the record, then checked. `slot` holds the ruleset
/// once it is made, and the test pull request once it is checked.
pub async fn make(
    github: &GitHub<'_>,
    inputs: &Inputs<'_>,
    slot: &mut Option<Made>,
) -> anyhow::Result<String> {
    let repository = &inputs.record.repository;
    let app = inputs.verify;

    // Step 2: the app's IDs.
    variable(
        github,
        repository,
        "TENIR_VERIFY_APP_ID",
        &app.id.to_string(),
    )
    .await?;
    variable(github, repository, "TENIR_VERIFY_CLIENT_ID", &app.client_id).await?;
    // Step 6: the repository of Tenir's image, tenir-dev's too, so that the
    // gate judges with the image the cluster runs, also on a record that
    // named another one before.
    variable(github, repository, IMAGE_VARIABLE, inputs.image_repository).await?;
    let image_repository = Some(inputs.image_repository.to_owned());

    // The owner's plan: environments and rulesets on a private repository
    // come with GitHub Pro or Team. Without them, the key is a repository
    // secret, and the keeper enforces the gate.
    let allowed = record::rulesets_allowed(github, inputs.record).await?;
    if allowed {
        environment(github, inputs).await?;
    } else {
        (inputs.say)(&format!(
            "{}'s plan allows no environment and no ruleset on a private repository: the gate's key goes to a secret of {repository}, and the keeper enforces the gate there.",
            repository.split('/').next().unwrap_or_default()
        ));
        exec::must(
            &Change::RepositorySecret {
                repository: repository.clone(),
                name: KEY_SECRET.to_owned(),
                from: app.key_file.clone(),
            },
            Duration::from_secs(60),
        )
        .await?;
        github
            .expect(
                Method::GET,
                &format!("/repos/{repository}/actions/secrets/{KEY_SECRET}"),
                None,
                &[200],
            )
            .await?;
    }

    // The workflow signs in with the record's secret TENIR_REGISTRY_AUTH
    // before it pulls Tenir's image and reads the images it checks, when a
    // registry asks for a sign-in: the person sets it, with read rights.
    if let Some(why) = sign_in_waits(github, inputs, allowed).await? {
        return Err(SignInMissing(why).into());
    }

    // Step 6: a read-only token that cannot approve.
    github
        .expect(
            Method::PUT,
            &format!("/repos/{repository}/actions/permissions/workflow"),
            Some(&json!({ "default_workflow_permissions": "read", "can_approve_pull_request_reviews": false })),
            &[204],
        )
        .await?;

    // Step 7: the ruleset, once, where the owner's plan allows it.
    let ruleset_id = if allowed {
        Some(ruleset_made(github, inputs).await?)
    } else {
        None
    };
    *slot = Some(Made {
        ruleset: ruleset_id,
        checked_with: None,
        image_repository: image_repository.clone(),
    });

    // Step 8: a pull request that changes only the README.
    let number = check(github, inputs).await?;
    *slot = Some(Made {
        ruleset: ruleset_id,
        checked_with: Some(number),
        image_repository,
    });
    let required = match ruleset_id {
        Some(id) => format!("ruleset tenir-gate {id}"),
        None => format!(
            "no environment and no ruleset, which {}'s plan allows none of on a private repository: the keeper enforces the gate",
            repository.split('/').next().unwrap_or_default()
        ),
    };
    Ok(format!(
        "{required}; the check tenir/verify on pull request {number} came from {} and passed",
        app.slug
    ))
}

/// The gate's workflow cannot read a registry that asks for a sign-in
/// until the person sets the record's secret `TENIR_REGISTRY_AUTH`.
#[derive(Debug)]
pub struct SignInMissing(pub String);

impl std::fmt::Display for SignInMissing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SignInMissing {}

/// Whether `image` asks this machine for a sign-in, read as anyone.
async fn asks_sign_in(repository: &str, image: Option<String>) -> bool {
    let probe = tenir_oci::registry::Probe {
        repository: repository.to_owned(),
        image,
        push: false,
        credentials: tenir_oci::registry::CredentialSource::None,
    };
    matches!(
        tenir_oci::registry::probe(&probe)
            .await
            .map(|r| r.anonymous_pull),
        Ok(tenir_oci::registry::Access::Denied { .. })
    )
}

/// Why the gate waits for the record's secret `TENIR_REGISTRY_AUTH`: Tenir's
/// image for the gate, or the registry of wrapped images, asks for a
/// sign-in, and the secret is not set, on the environment where the
/// owner's plan has environments, else on the repository. Tenir reads no
/// credential file: the person sets it with `gh`, from a Docker
/// configuration with read rights alone. `None` when it is set or not
/// needed.
async fn sign_in_waits(
    github: &GitHub<'_>,
    inputs: &Inputs<'_>,
    environments: bool,
) -> anyhow::Result<Option<String>> {
    let repository = &inputs.record.repository;
    let name = super::credentials::RECORD_SECRET;
    let image = format!("{}:{}", inputs.image_repository, env!("CARGO_PKG_VERSION"));
    let image_home = inputs
        .image_repository
        .rsplit_once('/')
        .map_or(inputs.image_repository, |(home, _)| home);
    let mut asking = Vec::new();
    if asks_sign_in(image_home, Some(image.clone())).await {
        asking.push(format!("Tenir's image {image}"));
    }
    if let Some(registry) = inputs.registry
        && asks_sign_in(registry, None).await
    {
        asking.push(format!("the registry {registry}"));
    }
    if asking.is_empty() {
        return Ok(None);
    }
    let (at, flag) = if environments {
        (
            format!("/repos/{repository}/environments/{ENVIRONMENT}/secrets/{name}"),
            format!(" --env {ENVIRONMENT}"),
        )
    } else {
        (
            format!("/repos/{repository}/actions/secrets/{name}"),
            String::new(),
        )
    };
    if github.get(&at).await.is_ok_and(|r| r.status == 200) {
        return Ok(None);
    }
    Ok(Some(format!(
        "{} asks for a sign-in, and the gate's workflow on GitHub's runners signs in with the record's secret {name}, which is not set. Set it from a Docker configuration whose auths hold read-only credentials for it, then run tenir onboard again:\ngh secret set {name} --repo {repository}{flag} < <your read-only Docker configuration>",
        asking.join(" and ")
    )))
}

/// Step 3: the environment, for the default branch alone, with the key.
async fn environment(github: &GitHub<'_>, inputs: &Inputs<'_>) -> anyhow::Result<()> {
    let repository = &inputs.record.repository;
    let branch = &inputs.record.default_branch;
    let app = inputs.verify;
    let environment = format!("/repos/{repository}/environments/{ENVIRONMENT}");
    github
        .expect(
            Method::PUT,
            &environment,
            Some(&json!({ "deployment_branch_policy": { "protected_branches": false, "custom_branch_policies": true } })),
            &[200],
        )
        .await?;
    let policies = github
        .expect(
            Method::GET,
            &format!("{environment}/deployment-branch-policies"),
            None,
            &[200],
        )
        .await?;
    let has_branch = policies["branch_policies"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|p| p["name"].as_str() == Some(branch.as_str()));
    if !has_branch {
        github
            .expect(
                Method::POST,
                &format!("{environment}/deployment-branch-policies"),
                Some(&json!({ "name": branch, "type": "branch" })),
                // 303: GitHub has the same branch's policy already.
                &[200, 201, 303],
            )
            .await?;
    }
    exec::must(
        &Change::EnvironmentSecret {
            repository: repository.clone(),
            environment: ENVIRONMENT.to_owned(),
            name: KEY_SECRET.to_owned(),
            from: app.key_file.clone(),
        },
        Duration::from_secs(60),
    )
    .await?;
    github
        .expect(
            Method::GET,
            &format!("{environment}/secrets/{KEY_SECRET}"),
            None,
            &[200],
        )
        .await?;
    Ok(())
}

/// The ruleset `tenir-gate` on the record, found or made: its ID.
async fn ruleset_made(github: &GitHub<'_>, inputs: &Inputs<'_>) -> anyhow::Result<u64> {
    let repository = &inputs.record.repository;
    let rulesets = github
        .expect(
            Method::GET,
            &format!("/repos/{repository}/rulesets"),
            None,
            &[200],
        )
        .await?;
    let found = rulesets
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| r["name"].as_str() == Some("tenir-gate"))
        .and_then(|r| r["id"].as_u64());
    Ok(match found {
        Some(id) => id,
        None => {
            (inputs.say)(&format!("Creating the ruleset tenir-gate on {repository}."));
            github
                .expect(
                    Method::POST,
                    &format!("/repos/{repository}/rulesets"),
                    Some(&ruleset(inputs.verify.id)),
                    &[201],
                )
                .await?["id"]
                .as_u64()
                .unwrap_or_default()
        }
    })
}

/// The test pull request, or the one a run before left open: its check must
/// come from the `tenir-verify` app and pass. It is closed, and its branch
/// deleted, once the check is posted.
async fn check(github: &GitHub<'_>, inputs: &Inputs<'_>) -> anyhow::Result<u64> {
    let repository = &inputs.record.repository;
    let owner = repository.split('/').next().unwrap_or_default();
    let open = github
        .expect(
            Method::GET,
            &format!("/repos/{repository}/pulls?state=open&head={owner}:{TRY_BRANCH}"),
            None,
            &[200],
        )
        .await?;
    let left = open.as_array().and_then(|pulls| pulls.first()).map(|pull| {
        (
            pull["number"].as_u64().unwrap_or_default(),
            pull["head"]["sha"].as_str().unwrap_or_default().to_owned(),
            pull["created_at"].as_str().unwrap_or_default().to_owned(),
        )
    });
    let (number, sha, opened) = match left {
        // A run before left it open once its gate run ended without the
        // check, such as before Tenir's image was in the registry: a new
        // pull request runs the gate again.
        Some((number, sha, opened))
            if completed_check(github, repository, &sha).await?.is_none()
                && ended_without_check(github, repository, &opened)
                    .await?
                    .is_some() =>
        {
            (inputs.say)(&format!(
                "The gate's run on pull request {number} ended without its check: closing it, and trying the gate again with a new one."
            ));
            close(github, repository, number).await?;
            open_pull(github, inputs).await?
        }
        Some(left) => left,
        None => open_pull(github, inputs).await?,
    };
    (inputs.say)(&format!(
        "Waiting for the gate's check on pull request {number}, which runs on GitHub's runners."
    ));
    let deadline = tokio::time::Instant::now() + CHECK_LIMIT;
    let waiting = github.patiently(inputs.say);
    let found = loop {
        let github = &waiting;
        if let Some(run) = completed_check(github, repository, &sha).await? {
            break run;
        }
        // A run of the gate's workflow that ended without posting the check
        // says why in its log, so the wait ends there.
        if let Some(run) = ended_without_check(github, repository, &opened).await? {
            let url = run["html_url"].as_str().unwrap_or_default().to_owned();
            if image_not_pulled(github, repository, &run).await {
                let image = format!("{}:{}", inputs.image_repository, env!("CARGO_PKG_VERSION"));
                if image_missing(inputs, &image).await {
                    return Err(ImageMissing { image, run: url }.into());
                }
                anyhow::bail!(
                    "the gate's workflow run {url} could not pull Tenir's image {image}, so it posted no tenir/verify on pull request {number}: its log says why. When the image is in a registry that asks for a sign-in, the gate pulls it with the record's secret TENIR_REGISTRY_AUTH, which you set"
                );
            }
            anyhow::bail!(
                "{}. The pull request stays open; run tenir onboard again to try the gate again",
                match came_to(github, repository, &run).await {
                    Some(run) => unjudged(number, &run),
                    None => format!(
                        "the gate's workflow run {url} ended {} without posting tenir/verify on pull request {number}: its page says why",
                        run["conclusion"].as_str().unwrap_or("without a conclusion")
                    ),
                }
            );
        }
        if tokio::time::Instant::now() >= deadline {
            if let Some(run) = github.gate_run(repository, number, &sha).await {
                anyhow::bail!(
                    "{}. It was waited for during {} minutes. The pull request stays open, and tenir onboard checks it again",
                    unjudged(number, &run),
                    CHECK_LIMIT.as_secs() / 60
                );
            }
            anyhow::bail!(
                "no check tenir/verify on pull request {number} within {} minutes: did the workflow run on GitHub's runners? It stays open, and tenir onboard checks it again",
                CHECK_LIMIT.as_secs() / 60
            );
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
    };
    close(github, repository, number).await?;
    github
        .expect(
            Method::DELETE,
            &format!("/repos/{repository}/git/refs/heads/{TRY_BRANCH}"),
            None,
            &[204, 422],
        )
        .await?;
    if found["app"]["id"].as_u64() != Some(inputs.verify.id) {
        anyhow::bail!(
            "the check tenir/verify on pull request {number} came from {}, not from the app {}: the ruleset requires it from {} alone, so check what else posts it",
            found["app"]["slug"].as_str().unwrap_or("another app"),
            inputs.verify.slug,
            inputs.verify.slug
        );
    }
    if found["conclusion"].as_str() != Some("success") {
        anyhow::bail!(
            "the gate's check on pull request {number}, which changes the README alone, ended {}: its page on GitHub says why",
            found["conclusion"]
                .as_str()
                .unwrap_or("without a conclusion")
        );
    }
    Ok(number)
}

/// The check `tenir/verify` on the commit `sha`, once completed.
async fn completed_check(
    github: &GitHub<'_>,
    repository: &str,
    sha: &str,
) -> anyhow::Result<Option<Value>> {
    let runs = github
        .expect(
            Method::GET,
            &format!("/repos/{repository}/commits/{sha}/check-runs?check_name=tenir/verify"),
            None,
            &[200],
        )
        .await?;
    Ok(runs["check_runs"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| r["status"].as_str() == Some("completed"))
        .cloned())
}

/// A run of the gate's workflow on a pull request, since `opened`, that
/// ended without success: it posted no check.
async fn ended_without_check(
    github: &GitHub<'_>,
    repository: &str,
    opened: &str,
) -> anyhow::Result<Option<Value>> {
    let workflows = github
        .expect(
            Method::GET,
            &format!("/repos/{repository}/actions/runs?event=pull_request_target&per_page=20"),
            None,
            &[200],
        )
        .await?;
    Ok(workflows["workflow_runs"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| {
            r["path"].as_str() == Some(WORKFLOW)
                && r["created_at"].as_str().unwrap_or_default() >= opened
                && r["status"].as_str() == Some("completed")
                && r["conclusion"].as_str() != Some("success")
        })
        .cloned())
}

/// That the gate said nothing on the test pull request, why, and what there
/// is to do about it. No full stop at the end.
fn unjudged(number: u64, run: &GateRun) -> String {
    let to_do = run
        .to_do()
        .map(|what| format!(". {what}"))
        .unwrap_or_default();
    format!(
        "the gate posted no tenir/verify on pull request {number}: {}{to_do}",
        run.words()
    )
}

/// What became of a run that ended without the check, as its job and
/// GitHub's notes on it say; `None` when GitHub does not say.
async fn came_to(github: &GitHub<'_>, repository: &str, run: &Value) -> Option<GateRun> {
    let id = run["id"].as_u64()?;
    let read = async |at: String| {
        github
            .get(&at)
            .await
            .ok()
            .filter(|answer| answer.status == 200)
            .map(|answer| answer.body)
    };
    let jobs = read(format!("/repos/{repository}/actions/runs/{id}/jobs")).await?;
    let notes = match gate_run::failed_job_id(&jobs) {
        Some(job) => read(format!("/repos/{repository}/check-runs/{job}/annotations")).await,
        None => None,
    };
    gate_run::read(run, &jobs, &notes.unwrap_or(Value::Null))
}

/// Whether the run's step that pulls Tenir's image failed, as the run's
/// jobs say; not when GitHub does not say.
async fn image_not_pulled(github: &GitHub<'_>, repository: &str, run: &Value) -> bool {
    let Some(id) = run["id"].as_u64() else {
        return false;
    };
    let Ok(jobs) = github
        .get(&format!("/repos/{repository}/actions/runs/{id}/jobs"))
        .await
    else {
        return false;
    };
    jobs.status == 200
        && jobs.body["jobs"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|job| job["steps"].as_array().into_iter().flatten())
            .any(|step| {
                step["name"].as_str() == Some(IMAGE_STEP)
                    && step["conclusion"].as_str() == Some("failure")
            })
}

/// Whether the registry of Tenir's image for the gate says it lacks
/// `image`, read as anyone.
async fn image_missing(inputs: &Inputs<'_>, image: &str) -> bool {
    let home = inputs
        .image_repository
        .rsplit_once('/')
        .map_or(inputs.image_repository, |(home, _)| home);
    let probe = tenir_oci::registry::Probe {
        repository: home.to_owned(),
        image: Some(image.to_owned()),
        push: false,
        credentials: tenir_oci::registry::CredentialSource::None,
    };
    matches!(
        tenir_oci::registry::probe(&probe)
            .await
            .map(|r| r.anonymous_pull),
        Ok(tenir_oci::registry::Access::Missing)
    )
}

/// The test pull request, closed.
async fn close(github: &GitHub<'_>, repository: &str, number: u64) -> anyhow::Result<()> {
    github
        .expect(
            Method::PATCH,
            &format!("/repos/{repository}/pulls/{number}"),
            Some(&json!({ "state": "closed" })),
            &[200],
        )
        .await?;
    Ok(())
}

/// The branch from the default branch's head, a line added to the README,
/// and the pull request: its number, its head, and when it was opened.
async fn open_pull(
    github: &GitHub<'_>,
    inputs: &Inputs<'_>,
) -> anyhow::Result<(u64, String, String)> {
    let repository = &inputs.record.repository;
    let branch = &inputs.record.default_branch;
    let head = github
        .expect(
            Method::GET,
            &format!("/repos/{repository}/git/ref/heads/{branch}"),
            None,
            &[200],
        )
        .await?;
    let base = head["object"]["sha"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let made = github
        .call(
            Method::POST,
            &format!("/repos/{repository}/git/refs"),
            Some(&json!({ "ref": format!("refs/heads/{TRY_BRANCH}"), "sha": base })),
        )
        .await?;
    match made.status {
        201 => {}
        // Left by a run before: it starts from the default branch again.
        422 => {
            github
                .expect(
                    Method::PATCH,
                    &format!("/repos/{repository}/git/refs/heads/{TRY_BRANCH}"),
                    Some(&json!({ "sha": base, "force": true })),
                    &[200],
                )
                .await?;
        }
        status => anyhow::bail!(
            "creating the branch {TRY_BRANCH} on {repository}: GitHub answered {status}: {}",
            made.message()
        ),
    }
    let readme = github
        .expect(
            Method::GET,
            &format!("/repos/{repository}/contents/README.md?ref={TRY_BRANCH}"),
            None,
            &[200],
        )
        .await?;
    let text = STANDARD.decode(
        readme["content"]
            .as_str()
            .unwrap_or_default()
            .replace('\n', ""),
    )?;
    let mut text = String::from_utf8(text)?;
    text.push_str("\nA first change, to try the gate.\n");
    let commit = github
        .expect(
            Method::PUT,
            &format!("/repos/{repository}/contents/README.md"),
            Some(&json!({
                "message": "Try the gate",
                "content": STANDARD.encode(text),
                "sha": readme["sha"],
                "branch": TRY_BRANCH,
            })),
            &[200, 201],
        )
        .await?;
    let sha = commit["commit"]["sha"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let pull = github
        .expect(
            Method::POST,
            &format!("/repos/{repository}/pulls"),
            Some(&json!({
                "title": "Try the gate",
                "head": TRY_BRANCH,
                "base": branch,
                "body": format!(
                    "A change to the README alone, to see that the check tenir/verify comes from the app {}. tenir onboard closes it once the check is posted.",
                    inputs.verify.slug
                ),
            })),
            &[201],
        )
        .await?;
    Ok((
        pull["number"].as_u64().unwrap_or_default(),
        sha,
        pull["created_at"].as_str().unwrap_or_default().to_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The guide's ruleset, as its `jq` writes it.
    #[test]
    fn the_ruleset_is_the_guide_s() {
        let guide = include_str!("../../../../../docs/guides/gate-setup.md");
        let at = guide
            .find("jq -n --argjson app")
            .expect("the guide's ruleset");
        let block = &guide[at..];
        for line in [
            "name: \"tenir-gate\", target: \"branch\", enforcement: \"active\",",
            "conditions: { ref_name: { include: [\"~DEFAULT_BRANCH\"], exclude: [] } },",
            "bypass_actors: [],",
            "required_status_checks: [ { context: \"tenir/verify\", integration_id: $app } ] } }",
        ] {
            assert!(block.contains(line), "the guide no longer says {line}");
        }
        let ours = ruleset(5_957_373);
        assert_eq!(ours["name"], "tenir-gate");
        assert_eq!(ours["enforcement"], "active");
        assert_eq!(ours["bypass_actors"], json!([]));
        let types: Vec<&str> = ours["rules"]
            .as_array()
            .expect("rules")
            .iter()
            .filter_map(|r| r["type"].as_str())
            .collect();
        assert_eq!(
            types,
            [
                "deletion",
                "non_fast_forward",
                "pull_request",
                "required_status_checks"
            ]
        );
        assert_eq!(
            ours["rules"][3]["parameters"]["required_status_checks"],
            json!([{ "context": "tenir/verify", "integration_id": 5_957_373 }])
        );
    }
}
