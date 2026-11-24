// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir login` signs a person in through the device flow of the `tenir`
//! GitHub App, and `tenir logout` signs them out. The sign-in is kept on the
//! person's machine, readable by them alone, and renewed with its refresh
//! token when it expires. What they may do comes from the charter, by the
//! login GitHub gives.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, bail};

#[derive(Debug, clap::Args)]
pub struct Login {
    /// The client ID of the `tenir` GitHub App.
    #[arg(long, env = "TENIR_GITHUB_CLIENT_ID")]
    pub client_id: String,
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
/// has expired or is about to.
pub async fn renewed(sign_in: SignIn) -> anyhow::Result<SignIn> {
    tenir_api::signin::renewed(sign_in)
        .await
        .map_err(|e| anyhow::anyhow!("{e}; run tenir login"))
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
    let sign_in = runtime.block_on(device_flow(
        &args.github,
        &args.api,
        &args.client_id,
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
