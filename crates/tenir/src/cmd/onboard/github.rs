// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! GitHub: whether `gh` is signed in and as whom, the owners the record may
//! belong to, whether the owner's plan allows a ruleset on a private
//! repository, the token's scopes, and a record repository or apps that are
//! there already. Every request is a `GET`, with the token of `gh`.
//!
//! How a plan is read without writing anything: for an organisation,
//! `GET /orgs/{org}` gives `plan.name` to an owner. For a personal account,
//! `/user` gives no plan to gh's token, so the probe reads the rules of the
//! default branch of one of the account's own private repositories that is
//! not a fork: GitHub answers 403, "Upgrade to GitHub Pro or make this
//! repository public to enable this feature.", on a plan with no rulesets.
//! An app made private is not shown at `GET /apps/{slug}` to gh's token,
//! but its bot is, at `GET /users/{slug}[bot]`.

use std::time::Duration;

use serde::Serialize;
use serde_json::Value;

use super::exec::{self, Read};
use super::finding::{Choice, Finding, Probe};
use super::plan;

/// The scopes onboarding needs, and why.
const SCOPES: [(&str, &str); 3] = [
    ("repo", "creating the private record repository"),
    ("read:org", "listing the organisations you own"),
    ("workflow", "committing the gate's workflow"),
];
/// What GitHub answers on a plan with no rulesets on private repositories.
const NO_RULESETS: &str = "Upgrade to GitHub Pro";

pub struct Inputs<'a> {
    pub api: &'a str,
    /// The owner chosen with `--owner` or kept in the state.
    pub owner: Option<&'a str>,
    pub repository: &'a str,
    pub cluster: &'a str,
    /// Whether the state keeps the `tenir-verify` app's key, and Tenir's app's.
    pub apps_kept: (bool, bool),
    /// The apps of the other onboardings on this machine, with the cluster
    /// of each.
    pub others_apps: &'a [(String, String)],
    /// The record repository the state says this onboarding made.
    pub made: Option<&'a super::record::Made>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Observed {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub login: Option<String>,
    /// The token's scopes, as GitHub names them; never the token.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scopes: Option<Vec<String>>,
    pub owners: Vec<Owner>,
    /// The owner the plan uses: the chosen one, or the default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub record: Option<Record>,
    pub apps: Vec<App>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Owner {
    pub login: String,
    /// `user` or `organization`.
    pub kind: &'static str,
    /// An organisation's plan, as GitHub names it to an owner.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// Whether its plan has rulesets on private repositories, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rulesets: Option<bool>,
    /// The repository the answer was read on, for a personal account.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_on: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Record {
    pub repository: String,
    pub there: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub private: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub charter: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct App {
    pub slug: String,
    /// Whether GitHub has an app of that name: its bot is there.
    pub on_github: bool,
    /// Whether this machine keeps its key.
    pub kept: bool,
}

pub async fn probe(inputs: &Inputs<'_>) -> (Vec<Finding>, Observed) {
    let limit = Duration::from_secs(15);
    let version = exec::run(&Read::GhVersion, limit).await;
    if let Err(exec::Error::NotInstalled(_)) = version {
        return unread(Finding::missing(
            "github.cli",
            Probe::Github,
            "gh, GitHub's command line, is not installed, or not on the PATH.",
            "install gh from https://cli.github.com, then sign in with gh auth login",
        ));
    }
    match exec::run(&Read::GhToken, limit).await {
        Err(e) => unread(Finding::unknown(
            "github.cli",
            Probe::Github,
            format!("gh could not be read: {e}."),
        )),
        Ok(output) if !output.success || output.stdout.trim().is_empty() => {
            unread(Finding::missing(
                "github.cli",
                Probe::Github,
                "gh is not signed in to github.com.",
                "gh auth login",
            ))
        }
        Ok(output) => {
            super::shown::hold("token", &output.stdout);
            with_token(inputs, output.stdout.trim()).await
        }
    }
}

fn unread(first: Finding) -> (Vec<Finding>, Observed) {
    let mut findings = vec![first];
    for id in [
        "github.scopes",
        "github.owner",
        "github.rulesets",
        "github.record",
        "github.apps",
    ] {
        findings.push(Finding::unknown(
            id,
            Probe::Github,
            "Not read: gh is not signed in.",
        ));
    }
    (findings, Observed::default())
}

/// An answer from GitHub's API.
struct Answer {
    status: u16,
    scopes: Option<String>,
    body: Value,
}

impl Answer {
    fn message(&self) -> &str {
        self.body["message"].as_str().unwrap_or_default()
    }
}

struct Api {
    http: reqwest::Client,
    base: String,
    token: String,
}

impl Api {
    /// A `GET`, the only method this probe sends.
    async fn get(&self, path: &str) -> Result<Answer, String> {
        let response = self
            .http
            .get(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", "2022-11-28")
            .header("user-agent", "tenir")
            .send()
            .await
            .map_err(|e| format!("GitHub did not answer: {}", e.without_url()))?;
        let status = response.status().as_u16();
        let scopes = response
            .headers()
            .get("x-oauth-scopes")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let body = response.json().await.unwrap_or(Value::Null);
        Ok(Answer {
            status,
            scopes,
            body,
        })
    }
}

/// The probe with the token `gh` gave, which stays in memory.
pub async fn with_token(inputs: &Inputs<'_>, token: &str) -> (Vec<Finding>, Observed) {
    let http = match reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .build()
    {
        Ok(http) => http,
        Err(e) => {
            return unread(Finding::unknown(
                "github.cli",
                Probe::Github,
                format!("No HTTP client: {e}."),
            ));
        }
    };
    let api = Api {
        http,
        base: inputs.api.trim_end_matches('/').to_owned(),
        token: token.to_owned(),
    };
    let mut observed = Observed::default();
    let mut findings = Vec::new();

    let user = match api.get("/user").await {
        Err(why) => {
            return unread(Finding::unknown(
                "github.cli",
                Probe::Github,
                format!("{why}."),
            ));
        }
        Ok(answer) if answer.status == 401 => {
            return unread(Finding::missing(
                "github.cli",
                Probe::Github,
                "gh's sign-in to github.com is not valid any more.",
                "gh auth login",
            ));
        }
        Ok(answer) if answer.status != 200 => {
            return unread(Finding::unknown(
                "github.cli",
                Probe::Github,
                format!(
                    "GitHub answered {} to /user: {}.",
                    answer.status,
                    answer.message()
                ),
            ));
        }
        Ok(answer) => answer,
    };
    let Some(login) = user.body["login"].as_str().map(str::to_owned) else {
        return unread(Finding::unknown(
            "github.cli",
            Probe::Github,
            "GitHub names no login for gh's token.",
        ));
    };
    findings.push(Finding::found(
        "github.cli",
        Probe::Github,
        format!("gh is signed in to github.com as {login}."),
    ));
    observed.login = Some(login.clone());
    let scopes: Option<Vec<String>> = user.scopes.as_deref().map(|header| {
        header
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    });
    findings.push(scopes_finding(scopes.as_deref()));
    observed.scopes = scopes;

    // The owners: the account, and the organisations the person owns.
    let mut owners = vec![Owner {
        login: login.clone(),
        kind: "user",
        plan: None,
        rulesets: None,
        read_on: None,
    }];
    let mut members_only = Vec::new();
    let orgs = api
        .get("/user/memberships/orgs?state=active&per_page=100")
        .await;
    let orgs_listed = matches!(&orgs, Ok(a) if a.status == 200);
    if let Ok(answer) = &orgs
        && answer.status == 200
    {
        for membership in answer.body.as_array().into_iter().flatten() {
            let Some(org) = membership["organization"]["login"].as_str() else {
                continue;
            };
            if membership["role"].as_str() == Some("admin") {
                owners.push(Owner {
                    login: org.to_owned(),
                    kind: "organization",
                    plan: None,
                    rulesets: None,
                    read_on: None,
                });
            } else {
                members_only.push(org.to_owned());
            }
        }
    }
    let plans = futures::future::join_all(owners.iter().map(|o| rulesets(&api, o))).await;
    for (owner, (plan, rulesets, read_on)) in owners.iter_mut().zip(plans) {
        owner.plan = plan;
        owner.rulesets = rulesets;
        owner.read_on = read_on;
    }
    let (owner_finding, owner) = owner_finding(inputs.owner, &owners, orgs_listed, &members_only);
    findings.push(owner_finding);
    observed.owners.clone_from(&owners);
    let Some(owner) = owner else {
        for id in ["github.rulesets", "github.record", "github.apps"] {
            findings.push(Finding::unknown(
                id,
                Probe::Github,
                "Not read: the owner is not one you may create a repository for.",
            ));
        }
        return (findings, observed);
    };
    observed.owner = Some(owner.login.clone());

    // The record repository, when it is there.
    let full = format!("{}/{}", owner.login, inputs.repository);
    let (record_finding, record, private_branch) =
        record(&api, &full, inputs.cluster, &login, inputs.made).await;

    // Rulesets: read on the record when it is there, private; otherwise the owner's plan.
    let rulesets_finding = if let Some(branch) = &private_branch {
        match rules_of(&api, &full, branch).await {
            Some(true) => Finding::found(
                "github.rulesets",
                Probe::Github,
                format!(
                    "{full} may have a ruleset: its owner's plan allows one on a private repository."
                ),
            ),
            Some(false) => no_rulesets(&owner),
            None => owner_rulesets(&owner),
        }
    } else {
        owner_rulesets(&owner)
    };
    findings.push(rulesets_finding);
    findings.push(record_finding);
    observed.record = Some(record);

    // The two apps, by their bots.
    let names = plan::app_names(&owner.login);
    let mut apps = Vec::new();
    for (slug, kept) in [
        (names.verify.clone(), inputs.apps_kept.0),
        (names.tenir.clone(), inputs.apps_kept.1),
    ] {
        let on_github = match api.get(&format!("/users/{slug}%5Bbot%5D")).await {
            Ok(answer) => answer.status == 200,
            Err(_) => false,
        };
        apps.push(App {
            slug,
            on_github,
            kept,
        });
    }
    findings.push(apps_finding(&owner, &apps, inputs.others_apps));
    observed.apps = apps;
    (findings, observed)
}

fn scopes_finding(scopes: Option<&[String]>) -> Finding {
    let Some(scopes) = scopes else {
        return Finding::unknown(
            "github.scopes",
            Probe::Github,
            "gh's token names no scopes: it may be a fine-grained token, which onboarding does not read.",
        )
        .with_fix("sign in with gh auth login, which gives repo, read:org and workflow");
    };
    // `admin:org` and `write:org` hold `read:org`.
    let has = |scope: &str| {
        scopes.iter().any(|s| s == scope)
            || (scope == "read:org" && scopes.iter().any(|s| s == "admin:org" || s == "write:org"))
    };
    let lacking: Vec<(&str, &str)> = SCOPES.into_iter().filter(|(s, _)| !has(s)).collect();
    if lacking.is_empty() {
        return Finding::found(
            "github.scopes",
            Probe::Github,
            "gh's token has repo, read:org and workflow.",
        );
    }
    let names: Vec<&str> = lacking.iter().map(|(s, _)| *s).collect();
    let why: Vec<String> = lacking
        .iter()
        .map(|(s, why)| format!("{s} for {why}"))
        .collect();
    Finding::missing(
        "github.scopes",
        Probe::Github,
        format!(
            "gh's token lacks {}. Onboarding needs {}.",
            names.join(" and "),
            why.join(", and ")
        ),
        format!("gh auth refresh -h github.com -s {}", names.join(",")),
    )
}

/// The owner's plan: its name, whether it has rulesets on private
/// repositories, and where that was read, for a personal account.
async fn rulesets(api: &Api, owner: &Owner) -> (Option<String>, Option<bool>, Option<String>) {
    if owner.kind == "organization" {
        let plan = api
            .get(&format!("/orgs/{}", owner.login))
            .await
            .ok()
            .filter(|a| a.status == 200)
            .and_then(|a| a.body["plan"]["name"].as_str().map(str::to_owned));
        let rulesets = plan.as_deref().map(|p| p != "free");
        return (plan, rulesets, None);
    }
    let Ok(answer) = api
        .get("/user/repos?visibility=private&affiliation=owner&sort=pushed&per_page=100")
        .await
    else {
        return (None, None, None);
    };
    let own = answer.body.as_array().into_iter().flatten().find(|r| {
        r["fork"].as_bool() == Some(false)
            && r["private"].as_bool() == Some(true)
            && r["owner"]["login"]
                .as_str()
                .is_some_and(|o| o.eq_ignore_ascii_case(&owner.login))
    });
    let Some(repository) = own else {
        return (None, None, None);
    };
    let full = repository["full_name"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let branch = repository["default_branch"]
        .as_str()
        .unwrap_or("main")
        .to_owned();
    let rulesets = rules_of(api, &full, &branch).await;
    (None, rulesets, rulesets.map(|_| full))
}

/// Whether a private repository may have rulesets: 200 yes, the 403 of a
/// plan without them no, anything else not known.
async fn rules_of(api: &Api, full: &str, branch: &str) -> Option<bool> {
    let answer = api
        .get(&format!("/repos/{full}/rules/branches/{branch}"))
        .await
        .ok()?;
    match answer.status {
        200 => Some(true),
        403 if answer.message().contains(NO_RULESETS) => Some(false),
        _ => None,
    }
}

fn owner_finding(
    chosen: Option<&str>,
    owners: &[Owner],
    orgs_listed: bool,
    members_only: &[String],
) -> (Finding, Option<Owner>) {
    let id = "github.owner";
    let names: Vec<String> = owners.iter().map(|o| o.login.clone()).collect();
    if let Some(chosen) = chosen {
        return match owners.iter().find(|o| o.login.eq_ignore_ascii_case(chosen)) {
            Some(owner) => (
                Finding::found(
                    id,
                    Probe::Github,
                    format!("The record's owner is {}, as chosen.", owner.login),
                ),
                Some(owner.clone()),
            ),
            None => (
                Finding::missing(
                    id,
                    Probe::Github,
                    format!(
                        "You are not an owner of {chosen}, so you cannot create the record and its apps there."
                    ),
                    format!(
                        "choose your account or an organisation you own with --owner: {}",
                        names.join(", ")
                    ),
                ),
                None,
            ),
        };
    }
    // The default: the first owner whose plan has rulesets, the account first.
    let default = owners
        .iter()
        .find(|o| o.rulesets == Some(true))
        .unwrap_or(&owners[0])
        .clone();
    let not_listed = if orgs_listed {
        String::new()
    } else {
        " Organisations are not listed: gh's token cannot read them.".to_owned()
    };
    let members = if members_only.is_empty() {
        String::new()
    } else {
        format!(
            " You are a member, not an owner, of {}.",
            members_only.join(", ")
        )
    };
    if owners.len() == 1 {
        return (
            Finding::found(
                id,
                Probe::Github,
                format!(
                    "The record's owner is {}, your account.{not_listed}{members}",
                    default.login
                ),
            ),
            Some(default),
        );
    }
    let mut options = vec![default.login.clone()];
    options.extend(names.into_iter().filter(|n| *n != default.login));
    let why = if default.rulesets == Some(true) {
        ", whose plan has rulesets on private repositories"
    } else {
        ""
    };
    let others = owners.iter().filter(|o| o.login != default.login);
    let with_rulesets = others.clone().filter(|o| o.rulesets == Some(true)).count();
    let count = others.count();
    let plural = if count == 1 { "" } else { "s" };
    (
        Finding::choose(
            id,
            Probe::Github,
            format!(
                "The record's owner is {} by default{why}. You may choose {count} other owner{plural}, \
                 {with_rulesets} of them with rulesets on private repositories.{members}",
                default.login,
            ),
            Choice {
                flag: "--owner",
                default: default.login.clone(),
                options,
            },
        ),
        Some(default),
    )
}

/// A plan with no rulesets on a private repository, such as GitHub Free:
/// onboarding goes on, adds no ruleset, and the keeper enforces the gate.
fn no_rulesets(owner: &Owner) -> Finding {
    let plan = if owner.kind == "organization" {
        format!("{} is on GitHub Free, which has", owner.login)
    } else {
        format!("{}'s plan has", owner.login)
    };
    Finding::found(
        "github.rulesets",
        Probe::Github,
        format!(
            "{plan} no rulesets on a private repository, so onboarding adds no ruleset to the record: the keeper enforces the gate there, and lets nothing reach the cluster that did not pass it."
        ),
    )
}

fn owner_rulesets(owner: &Owner) -> Finding {
    let id = "github.rulesets";
    match (owner.rulesets, owner.kind) {
        (Some(false), _) => no_rulesets(owner),
        (Some(true), "organization") => Finding::found(
            id,
            Probe::Github,
            format!(
                "{} is on GitHub's {} plan, which has rulesets on private repositories.",
                owner.login,
                owner.plan.as_deref().unwrap_or("paid")
            ),
        ),
        (Some(true), _) => Finding::found(
            id,
            Probe::Github,
            format!(
                "{}'s plan has rulesets on private repositories, as read on {}.",
                owner.login,
                owner.read_on.as_deref().unwrap_or("a private repository")
            ),
        ),
        (None, "organization") => Finding::unknown(
            id,
            Probe::Github,
            format!(
                "GitHub does not show {}'s plan to gh's token.",
                owner.login
            ),
        )
        .with_fix("the step record checks it on the record repository right after creating it, before any app is made"),
        (None, _) => Finding::unknown(
            id,
            Probe::Github,
            format!(
                "{} has no private repository of its own to read the plan from.",
                owner.login
            ),
        )
        .with_fix("the step record checks it on the record repository right after creating it, before any app is made"),
    }
}

/// The record repository: the finding, what was read, and its default
/// branch when it is there and private, so that its rules can be read.
async fn record(
    api: &Api,
    full: &str,
    cluster: &str,
    login: &str,
    made: Option<&super::record::Made>,
) -> (Finding, Record, Option<String>) {
    let id = "github.record";
    let mut record = Record {
        repository: full.to_owned(),
        there: false,
        private: None,
        charter: None,
    };
    let answer = match api.get(&format!("/repos/{full}")).await {
        Err(why) => {
            return (
                Finding::unknown(id, Probe::Github, format!("{why}.")),
                record,
                None,
            );
        }
        Ok(answer) => answer,
    };
    match answer.status {
        404 => {
            return (
                Finding::made_by_a_step(
                    id,
                    Probe::Github,
                    format!("{full} is not there yet."),
                    "the step record creates it, private",
                ),
                record,
                None,
            );
        }
        200 => {}
        status => {
            return (
                Finding::unknown(
                    id,
                    Probe::Github,
                    format!("GitHub answered {status} for {full}: {}.", answer.message()),
                ),
                record,
                None,
            );
        }
    }
    record.there = true;
    let private = answer.body["private"].as_bool().unwrap_or(false);
    record.private = Some(private);
    let branch = Some(
        answer.body["default_branch"]
            .as_str()
            .unwrap_or("main")
            .to_owned(),
    );
    let other_name = "choose another name with --record";
    if !private {
        return (
            Finding::missing(
                id,
                Probe::Github,
                format!("{full} is there and public; the record must be private."),
                other_name,
            ),
            record,
            None,
        );
    }
    if answer.body["permissions"]["admin"].as_bool() == Some(false) {
        return (
            Finding::missing(
                id,
                Probe::Github,
                format!("{full} is there, and {login} is not an admin of it."),
                other_name,
            ),
            record,
            branch,
        );
    }
    let charter = api
        .get(&format!("/repos/{full}/contents/charter/{cluster}.yaml"))
        .await;
    let finding = match charter {
        Ok(a) if a.status == 200 => {
            record.charter = Some(true);
            Finding::found(
                id,
                Probe::Github,
                format!("{full} is there, private, and holds the charter of {cluster}."),
            )
        }
        Ok(a) if a.status == 404 && a.message().contains("empty") => {
            record.charter = Some(false);
            Finding::made_by_a_step(
                id,
                Probe::Github,
                format!("{full} is there, private and empty."),
                "the step record writes its first commit",
            )
        }
        Ok(a) if a.status == 404 => {
            record.charter = Some(false);
            // This onboarding made it, and stopped before its first commit.
            let begun = match made.filter(|m| m.repository == full && m.commit.is_none()) {
                Some(_) => begun(api, full, branch.as_deref().unwrap_or("main"), cluster).await,
                None => Ok(false),
            };
            match begun {
                Ok(true) => Finding::made_by_a_step(
                    id,
                    Probe::Github,
                    format!(
                        "{full} is there, private, made by this onboarding and not written yet."
                    ),
                    "the step record writes its first commit",
                ),
                Ok(false) => Finding::missing(
                    id,
                    Probe::Github,
                    format!("{full} is there and holds no charter of {cluster}."),
                    format!("{other_name}: {}", super::record::NO_OTHER_FILES),
                ),
                Err(why) => Finding::unknown(id, Probe::Github, format!("{why:#}.")),
            }
        }
        Ok(a) => Finding::unknown(
            id,
            Probe::Github,
            format!(
                "GitHub answered {} for {full}'s charter: {}.",
                a.status,
                a.message()
            ),
        ),
        Err(why) => Finding::unknown(id, Probe::Github, format!("{why}.")),
    };
    (finding, record, branch)
}

/// Whether the record holds only the commit GitHub made it with.
async fn begun(api: &Api, full: &str, branch: &str, cluster: &str) -> anyhow::Result<bool> {
    let github = super::gh::GitHub::new(&api.base, &api.token)?;
    super::record::holds_only_the_initial_commit(&github, full, branch, cluster).await
}

fn apps_finding(owner: &Owner, apps: &[App], others: &[(String, String)]) -> Finding {
    let id = "github.apps";
    let slugs: Vec<&str> = apps.iter().map(|a| a.slug.as_str()).collect();
    if apps.iter().all(|a| a.kept) {
        return Finding::found(
            id,
            Probe::Github,
            format!(
                "The apps {} are made, and this machine keeps their keys.",
                slugs.join(" and ")
            ),
        );
    }
    let of_another = |app: &&App| others.iter().find(|(slug, _)| *slug == app.slug);
    if let Some(taken) = apps.iter().find(|a| a.on_github && !a.kept) {
        if let Some((_, cluster)) = of_another(&taken) {
            return Finding::missing(
                id,
                Probe::Github,
                format!(
                    "The app {} is {cluster}'s, which was onboarded from this machine under the same owner.",
                    taken.slug
                ),
                format!(
                    "leave it, since {cluster} needs it, and choose another owner for this cluster with --owner"
                ),
            );
        }
        let settings = if owner.kind == "organization" {
            format!(
                "https://github.com/organizations/{}/settings/apps/{}/advanced",
                owner.login, taken.slug
            )
        } else {
            format!("https://github.com/settings/apps/{}/advanced", taken.slug)
        };
        return Finding::missing(
            id,
            Probe::Github,
            format!(
                "An app named {} is on GitHub already, and this machine keeps no key of it.",
                taken.slug
            ),
            format!(
                "if it is yours, delete it at {settings}, since GitHub never gives a key back; otherwise choose another owner with --owner"
            ),
        );
    }
    let to_make: Vec<&str> = apps
        .iter()
        .filter(|a| !a.kept)
        .map(|a| a.slug.as_str())
        .collect();
    Finding::made_by_a_step(
        id,
        Probe::Github,
        format!("The apps {} are not made yet.", to_make.join(" and ")),
        "the steps verify-app and tenir-app make them, with a click each on GitHub",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::onboard::finding::{FixBy, Status};
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const TOKEN: &str = "gho_standInTokenForTheProbeOnly0000000000";
    const PLAIN: &str = "repo, read:org, gist, workflow";

    /// A stand-in of GitHub: alice, on a plan that `rules` decides,
    /// with `orgs` she belongs to as (name, role, plan).
    async fn github(scopes: &str, rules: u16, orgs: &[(&str, &str, &str)]) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/user"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("x-oauth-scopes", scopes)
                    .set_body_json(json!({ "login": "alice", "plan": null })),
            )
            .mount(&server)
            .await;
        let memberships: Vec<Value> = orgs
            .iter()
            .map(|(org, role, _)| json!({ "organization": { "login": org }, "role": role, "state": "active" }))
            .collect();
        Mock::given(method("GET"))
            .and(path("/user/memberships/orgs"))
            .respond_with(ResponseTemplate::new(200).set_body_json(memberships))
            .mount(&server)
            .await;
        for (org, _, plan) in orgs {
            Mock::given(method("GET"))
                .and(path(format!("/orgs/{org}")))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(json!({ "login": org, "plan": { "name": plan } })),
                )
                .mount(&server)
                .await;
        }
        Mock::given(method("GET"))
            .and(path("/user/repos"))
            .and(query_param("visibility", "private"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                { "full_name": "bob/shared", "fork": false, "private": true, "owner": { "login": "bob" }, "default_branch": "main" },
                { "full_name": "alice/fork", "fork": true, "private": true, "owner": { "login": "alice" }, "default_branch": "main" },
                { "full_name": "alice/notes", "fork": false, "private": true, "owner": { "login": "alice" }, "default_branch": "trunk" },
            ])))
            .mount(&server)
            .await;
        let answer = if rules == 200 {
            ResponseTemplate::new(200).set_body_json(json!([]))
        } else {
            ResponseTemplate::new(rules).set_body_json(json!({
                "message": "Upgrade to GitHub Pro or make this repository public to enable this feature.",
            }))
        };
        Mock::given(method("GET"))
            .and(path("/repos/alice/notes/rules/branches/trunk"))
            .respond_with(answer)
            .mount(&server)
            .await;
        server
    }

    fn inputs(api: &str) -> Inputs<'_> {
        Inputs {
            api,
            owner: None,
            repository: "tenir-record",
            cluster: "tenir",
            apps_kept: (false, false),
            others_apps: &[],
            made: None,
        }
    }

    fn by_id<'a>(findings: &'a [Finding], id: &str) -> &'a Finding {
        findings.iter().find(|f| f.id == id).expect(id)
    }

    async fn only_gets(server: &MockServer) {
        let requests = server.received_requests().await.expect("recorded");
        assert!(!requests.is_empty());
        for r in requests {
            assert_eq!(r.method.as_str(), "GET", "{} {}", r.method, r.url);
            assert_eq!(
                r.headers.get("authorization").and_then(|v| v.to_str().ok()),
                Some(format!("Bearer {TOKEN}").as_str())
            );
        }
    }

    #[tokio::test]
    async fn a_plain_sign_in_on_github_pro_with_nothing_made_yet() {
        let server = github(PLAIN, 200, &[]).await;
        let uri = server.uri();
        let (findings, observed) = with_token(&inputs(&uri), TOKEN).await;
        assert_eq!(
            by_id(&findings, "github.cli").what,
            "gh is signed in to github.com as alice."
        );
        assert_eq!(by_id(&findings, "github.scopes").status, Status::Found);
        assert_eq!(by_id(&findings, "github.owner").status, Status::Found);
        let rulesets = by_id(&findings, "github.rulesets");
        assert_eq!(rulesets.status, Status::Found);
        assert!(rulesets.what.contains("alice/notes"), "{}", rulesets.what);
        for id in ["github.record", "github.apps"] {
            let f = by_id(&findings, id);
            assert_eq!(f.status, Status::Missing, "{f:?}");
            assert_eq!(f.fix_by, Some(FixBy::Onboard), "{f:?}");
            assert!(!f.blocks());
        }
        assert_eq!(observed.owner.as_deref(), Some("alice"));
        assert_eq!(
            observed.scopes.as_deref(),
            Some(
                ["repo", "read:org", "gist", "workflow"]
                    .map(str::to_owned)
                    .as_slice()
            )
        );
        only_gets(&server).await;
        let json = serde_json::to_string(&(findings, observed)).expect("JSON");
        assert!(
            !json.contains(TOKEN),
            "the token is never in what the probe gives"
        );
    }

    #[tokio::test]
    async fn a_token_without_workflow_is_missing_with_the_refresh() {
        let server = github(
            "admin:public_key, gist, read:org, repo, write:packages",
            200,
            &[],
        )
        .await;
        let uri = server.uri();
        let (findings, _) = with_token(&inputs(&uri), TOKEN).await;
        let scopes = by_id(&findings, "github.scopes");
        assert_eq!(scopes.status, Status::Missing);
        assert!(scopes.blocks());
        assert_eq!(
            scopes.fix.as_deref(),
            Some("gh auth refresh -h github.com -s workflow")
        );
        assert_eq!(
            scopes.what,
            "gh's token lacks workflow. Onboarding needs workflow for committing the gate's workflow."
        );
    }

    #[tokio::test]
    async fn a_free_account_has_no_rulesets_and_the_owner_is_a_choice() {
        let server = github(
            PLAIN,
            403,
            &[
                ("acme", "admin", "team"),
                ("free-org", "admin", "free"),
                ("big", "member", "team"),
            ],
        )
        .await;
        let uri = server.uri();
        let (findings, observed) = with_token(&inputs(&uri), TOKEN).await;
        let owner = by_id(&findings, "github.owner");
        assert_eq!(owner.status, Status::Choose);
        let choice = owner.choice.as_ref().expect("choice");
        assert_eq!(
            choice.default, "acme",
            "the first owner whose plan has rulesets"
        );
        assert_eq!(choice.options, ["acme", "alice", "free-org"]);
        assert!(
            owner.what.contains("a member, not an owner, of big"),
            "{}",
            owner.what
        );
        assert_eq!(by_id(&findings, "github.rulesets").status, Status::Found);
        assert_eq!(observed.owner.as_deref(), Some("acme"));

        // The account chosen, its plan is the one judged.
        let chosen = Inputs {
            owner: Some("alice"),
            ..inputs(&uri)
        };
        let (findings, _) = with_token(&chosen, TOKEN).await;
        let rulesets = by_id(&findings, "github.rulesets");
        assert_eq!(rulesets.status, Status::Found, "no paid plan is needed");
        assert!(!rulesets.blocks());
        assert!(
            rulesets.what.contains("the keeper enforces the gate"),
            "{}",
            rulesets.what
        );
        assert!(!rulesets.what.contains("Pro"), "{}", rulesets.what);
        let chosen = Inputs {
            owner: Some("free-org"),
            ..inputs(&uri)
        };
        let (findings, _) = with_token(&chosen, TOKEN).await;
        assert!(
            by_id(&findings, "github.rulesets")
                .what
                .contains("GitHub Free")
        );
        let chosen = Inputs {
            owner: Some("big"),
            ..inputs(&uri)
        };
        let (findings, _) = with_token(&chosen, TOKEN).await;
        let owner = by_id(&findings, "github.owner");
        assert_eq!(owner.status, Status::Missing);
        assert!(owner.blocks());
        only_gets(&server).await;
    }

    #[tokio::test]
    async fn without_a_private_repository_the_plan_is_unknown() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/user"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("x-oauth-scopes", PLAIN)
                    .set_body_json(json!({ "login": "alice" })),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/user/repos"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .mount(&server)
            .await;
        let uri = server.uri();
        let (findings, _) = with_token(&inputs(&uri), TOKEN).await;
        let rulesets = by_id(&findings, "github.rulesets");
        assert_eq!(rulesets.status, Status::Unknown);
        assert!(!rulesets.blocks());
        assert!(rulesets.what.contains("no private repository of its own"));
    }

    #[tokio::test]
    async fn a_record_and_apps_that_are_there() {
        let server = github(PLAIN, 200, &[]).await;
        Mock::given(method("GET"))
            .and(path("/repos/alice/tenir-record"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "private": true, "default_branch": "main", "permissions": { "admin": true },
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/repos/alice/tenir-record/rules/branches/main"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(
                "/repos/alice/tenir-record/contents/charter/tenir.yaml",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "type": "file" })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/users/tenir-alice%5Bbot%5D"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "type": "Bot" })))
            .mount(&server)
            .await;
        let uri = server.uri();
        let (findings, observed) = with_token(&inputs(&uri), TOKEN).await;
        assert_eq!(by_id(&findings, "github.record").status, Status::Found);
        let rulesets = by_id(&findings, "github.rulesets");
        assert!(
            rulesets
                .what
                .starts_with("alice/tenir-record may have a ruleset"),
            "{}",
            rulesets.what
        );
        let apps = by_id(&findings, "github.apps");
        assert_eq!(apps.status, Status::Missing);
        assert!(
            apps.blocks(),
            "an app whose key is lost waits for the person"
        );
        assert!(
            apps.fix.as_deref().is_some_and(
                |f| f.contains("https://github.com/settings/apps/tenir-alice/advanced")
            ),
            "{apps:?}"
        );
        assert_eq!(observed.apps.iter().filter(|a| a.on_github).count(), 1);

        let kept = Inputs {
            apps_kept: (true, true),
            ..inputs(&uri)
        };
        let (findings, _) = with_token(&kept, TOKEN).await;
        assert_eq!(by_id(&findings, "github.apps").status, Status::Found);
        only_gets(&server).await;
    }

    #[tokio::test]
    async fn a_public_or_foreign_repository_is_not_a_record() {
        let server = github(PLAIN, 200, &[]).await;
        Mock::given(method("GET"))
            .and(path("/repos/alice/tenir-record"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "private": false })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/repos/alice/notes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "private": true, "default_branch": "trunk", "permissions": { "admin": true },
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/repos/alice/notes/contents/charter/tenir.yaml"))
            .respond_with(
                ResponseTemplate::new(404).set_body_json(json!({ "message": "Not Found" })),
            )
            .mount(&server)
            .await;
        let uri = server.uri();
        let (findings, _) = with_token(&inputs(&uri), TOKEN).await;
        let record = by_id(&findings, "github.record");
        assert_eq!(record.status, Status::Missing);
        assert!(record.blocks());
        assert!(record.what.contains("public"));
        let notes = Inputs {
            repository: "notes",
            ..inputs(&uri)
        };
        let (findings, _) = with_token(&notes, TOKEN).await;
        let record = by_id(&findings, "github.record");
        assert_eq!(
            record.what,
            "alice/notes is there and holds no charter of tenir."
        );
        assert!(record.blocks());
    }

    #[tokio::test]
    async fn a_sign_in_that_expired() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/user"))
            .respond_with(
                ResponseTemplate::new(401).set_body_json(json!({ "message": "Bad credentials" })),
            )
            .mount(&server)
            .await;
        let uri = server.uri();
        let (findings, _) = with_token(&inputs(&uri), TOKEN).await;
        let cli = by_id(&findings, "github.cli");
        assert_eq!(cli.status, Status::Missing);
        assert_eq!(cli.fix.as_deref(), Some("gh auth login"));
    }
}
