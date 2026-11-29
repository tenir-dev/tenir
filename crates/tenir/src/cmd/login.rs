// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir login` signs a person in through the device flow of the `tenir`
//! GitHub App, and `tenir logout` signs them out. The sign-in is kept on the
//! person's machine, readable by them alone, and renewed with its refresh
//! token when it expires. What they may do comes from the charter, by the
//! login GitHub gives.
//!
//! Beside the sign-in, `tenir onboard` keeps its context: the record
//! repository, Tenir's app's Client ID and the file of its client secret,
//! the `tenir-verify` app's ID, and the keeper's address. Each command takes
//! what its flag and its variable leave out from there, so that nothing has
//! to be exported. The context holds no secret.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context as _, bail};

#[derive(Debug, clap::Args)]
pub struct Login {
    /// The client ID of the `tenir` GitHub App. Without it, the one that
    /// `tenir onboard` keeps beside the sign-in.
    #[arg(long, env = "TENIR_GITHUB_CLIENT_ID")]
    pub client_id: Option<String>,
    /// GitHub, where the device flow runs.
    #[arg(long, default_value = "https://github.com")]
    pub github: String,
    /// GitHub's API, which names the person.
    #[arg(long, default_value = "https://api.github.com")]
    pub api: String,
}

pub use tenir_api::signin::SignIn;

/// Where the sign-in is kept: `$TENIR_HOME/login.json`, or under the
/// user's configuration directory.
pub fn path() -> anyhow::Result<PathBuf> {
    if let Ok(home) = std::env::var("TENIR_HOME") {
        return Ok(PathBuf::from(home).join("login.json"));
    }
    let home = std::env::var("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home).join(".config/tenir/login.json"))
}

/// Keeps the sign-in where only its owner can read it.
pub fn save(sign_in: &SignIn) -> anyhow::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let path = path()?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let _ = std::fs::remove_file(&path);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .with_context(|| format!("writing {}", path.display()))?;
    file.write_all(serde_json::to_string_pretty(sign_in)?.as_bytes())?;
    Ok(())
}

/// The keeper's address without a flag, a variable or a context: the
/// port-forward's.
pub const DEFAULT_KEEPER: &str = "http://127.0.0.1:8080";

/// What `tenir onboard` knows that the other commands need. A flag or its
/// variable comes first, and the context fills what neither gives.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Context {
    /// The record repository, `owner/name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<String>,
    /// The Client ID of Tenir's app, which signs people in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    /// The file that holds that app's client secret, readable by the person
    /// alone. A sign-in that the app's install made renews only with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret_file: Option<PathBuf>,
    /// The ID of the app `tenir-verify`, whose check alone is the gate's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_app: Option<u64>,
    /// The keeper's address, once Tenir is installed and answers there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keeper: Option<String>,
}

/// Where the context is kept: `context.json`, beside `login.json`.
pub fn context_path() -> anyhow::Result<PathBuf> {
    Ok(path()?.with_file_name("context.json"))
}

pub fn context() -> anyhow::Result<Option<Context>> {
    let path = context_path()?;
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(Some(
            serde_json::from_str(&text).with_context(|| format!("reading {}", path.display()))?,
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// Keeps the context where only its owner can read it.
pub fn save_context(context: &Context) -> anyhow::Result<PathBuf> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let path = context_path()?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let _ = std::fs::remove_file(&path);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .with_context(|| format!("writing {}", path.display()))?;
    file.write_all(serde_json::to_string_pretty(context)?.as_bytes())?;
    Ok(path)
}

/// The record repository: the one given, else the context's.
pub fn record(given: Option<&str>) -> anyhow::Result<String> {
    if let Some(given) = given {
        return Ok(given.to_owned());
    }
    context()?
        .and_then(|c| c.record)
        .context("--repo or TENIR_RECORD_REPOSITORY names the record repository, as owner/name")
}

/// The `tenir-verify` app's ID: the one given, else the context's.
pub fn verify_app(given: Option<u64>) -> anyhow::Result<Option<u64>> {
    if given.is_some() {
        return Ok(given);
    }
    Ok(context()?.and_then(|c| c.verify_app))
}

/// The keeper's address: the one given, else the context's. A context
/// without one yet says so; with no context, the port-forward's address.
pub fn keeper(given: Option<&str>) -> anyhow::Result<String> {
    if let Some(given) = given {
        return Ok(given.to_owned());
    }
    match context()? {
        Some(Context {
            keeper: Some(keeper),
            ..
        }) => Ok(keeper),
        Some(_) => bail!(
            "the keeper's address is not known yet: tenir onboard keeps it in {} once it has installed Tenir; until then give --keeper or TENIR_KEEPER",
            context_path()?.display()
        ),
        None => Ok(DEFAULT_KEEPER.to_owned()),
    }
}

pub fn load() -> anyhow::Result<Option<SignIn>> {
    let path = path()?;
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(Some(
            serde_json::from_str(&text).with_context(|| format!("reading {}", path.display()))?,
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// The device flow: the person opens the page and types the code that
/// `show` gives them, and the token comes once they have.
pub async fn device_flow(
    github: &str,
    api: &str,
    client_id: &str,
    show: impl Fn(&str, &str),
) -> anyhow::Result<SignIn> {
    let started = tenir_api::signin::start(github, api, client_id).await?;
    show(&started.page, &started.code);
    tenir_api::signin::finish(&started)
        .await
        .map_err(|e| anyhow::anyhow!("{e}; run tenir login again"))
}

/// The sign-in with a fresh token, renewed with its refresh token when it
/// has expired or is about to: with the app's client secret, read from its
/// file, when the context names the app that made the sign-in.
pub async fn renewed(sign_in: SignIn) -> anyhow::Result<SignIn> {
    let due = sign_in
        .expires_at
        .is_some_and(|at| at <= jiff::Timestamp::now().as_second() + 60);
    let secret = if due { secret_for(&sign_in)? } else { None };
    tenir_api::signin::renewed_with(sign_in, secret.as_deref())
        .await
        .map_err(|e| anyhow::anyhow!("{e}; run tenir login"))
}

/// The client secret of the app that made `sign_in`, from the file that the
/// context names; never kept anywhere else.
fn secret_for(sign_in: &SignIn) -> anyhow::Result<Option<String>> {
    let Some(Context {
        client_id: Some(client_id),
        client_secret_file: Some(file),
        ..
    }) = context()?
    else {
        return Ok(None);
    };
    if client_id != sign_in.client_id {
        return Ok(None);
    }
    let secret = std::fs::read_to_string(&file)
        .with_context(|| format!("reading the client secret's file {}", file.display()))?;
    Ok(Some(secret.trim().to_owned()))
}

/// The person's sign-in for a command, renewed and kept when it needed it;
/// without one, how to get one.
pub async fn identity() -> anyhow::Result<SignIn> {
    let Some(sign_in) = load()? else {
        bail!("you are not signed in: run tenir login");
    };
    let fresh = renewed(sign_in.clone()).await?;
    if fresh != sign_in {
        save(&fresh)?;
    }
    Ok(fresh)
}

pub fn run(args: &Login) -> anyhow::Result<ExitCode> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    let client_id = match &args.client_id {
        Some(id) => id.clone(),
        None => context()?
            .and_then(|c| c.client_id)
            .context("--client-id or TENIR_GITHUB_CLIENT_ID names the tenir app's Client ID")?,
    };
    let sign_in = runtime.block_on(device_flow(
        &args.github,
        &args.api,
        &client_id,
        |page, code| {
            println!("Open {page} and enter {code}.");
        },
    ))?;
    save(&sign_in)?;
    println!("Signed in as {}.", sign_in.login);
    Ok(ExitCode::SUCCESS)
}

pub fn logout() -> anyhow::Result<ExitCode> {
    let path = path()?;
    match std::fs::remove_file(&path) {
        Ok(()) => println!("Signed out."),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => println!("You were not signed in."),
        Err(e) => return Err(e).with_context(|| format!("removing {}", path.display())),
    }
    Ok(ExitCode::SUCCESS)
}

/// `tenir whoami`: who this machine is signed in as, renewing the sign-in
/// when it has expired.
pub fn whoami() -> anyhow::Result<ExitCode> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    let sign_in = runtime.block_on(identity())?;
    println!("Signed in as {}.", sign_in.login);
    Ok(ExitCode::SUCCESS)
}
