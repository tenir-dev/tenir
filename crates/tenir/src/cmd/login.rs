// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir login` signs a person in through the device flow of the `tenir`
//! GitHub App, and `tenir logout` signs them out. The sign-in is kept on the
//! person's machine, readable by them alone, and renewed with its refresh
//! token when it expires. What they may do comes from the charter, by the
//! login GitHub gives.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";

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

/// A person's sign-in, as `tenir login` keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignIn {
    pub login: String,
    pub client_id: String,
    pub github: String,
    pub token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    /// When the token expires, in seconds since 1970.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
}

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

fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

/// A form, as `application/x-www-form-urlencoded`.
fn encoded(form: &[(&str, &str)]) -> String {
    let escape = |text: &str| -> String {
        text.bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    (b as char).to_string()
                }
                _ => format!("%{b:02X}"),
            })
            .collect()
    };
    form.iter()
        .map(|(k, v)| format!("{}={}", escape(k), escape(v)))
        .collect::<Vec<_>>()
        .join("&")
}

async fn post(client: &reqwest::Client, url: &str, form: &[(&str, &str)]) -> anyhow::Result<Value> {
    Ok(client
        .post(url)
        .header("accept", "application/json")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(encoded(form))
        .send()
        .await
        .with_context(|| format!("reaching {url}"))?
        .json()
        .await?)
}

fn token_from(answer: &Value) -> Option<(String, Option<String>, Option<i64>)> {
    let token = answer["access_token"].as_str()?.to_owned();
    let refresh = answer["refresh_token"].as_str().map(str::to_owned);
    let expires = answer["expires_in"].as_i64().map(|s| now() + s);
    Some((token, refresh, expires))
}

/// The device flow: the person opens the page and types the code that
/// `show` gives them, and the token comes once they have.
pub async fn device_flow(
    github: &str,
    api: &str,
    client_id: &str,
    show: impl Fn(&str, &str),
) -> anyhow::Result<SignIn> {
    let client = reqwest::Client::new();
    let code = post(
        &client,
        &format!("{github}/login/device/code"),
        &[("client_id", client_id)],
    )
    .await?;
    let device = code["device_code"]
        .as_str()
        .with_context(|| format!("GitHub gave no device code: {code}"))?;
    show(
        code["verification_uri"]
            .as_str()
            .unwrap_or("https://github.com/login/device"),
        code["user_code"].as_str().unwrap_or_default(),
    );
    let mut interval = code["interval"].as_u64().unwrap_or(5);
    let answer = loop {
        tokio::time::sleep(Duration::from_secs(interval)).await;
        let answer = post(
            &client,
            &format!("{github}/login/oauth/access_token"),
            &[
                ("client_id", client_id),
                ("device_code", device),
                ("grant_type", DEVICE_GRANT),
            ],
        )
        .await?;
        match answer["error"].as_str() {
            None => break answer,
            Some("authorization_pending") => {}
            Some("slow_down") => interval += 5,
            Some("expired_token") => {
                bail!("the code expired before it was entered; run tenir login again")
            }
            Some("access_denied") => bail!("the sign-in was refused"),
            Some(other) => bail!("GitHub refused the sign-in: {other}"),
        }
    };
    let (token, refresh_token, expires_at) =
        token_from(&answer).with_context(|| format!("GitHub gave no token: {answer}"))?;
    let user: Value = client
        .get(format!("{api}/user"))
        .bearer_auth(&token)
        .header("user-agent", "tenir")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(SignIn {
        login: user["login"]
            .as_str()
            .context("GitHub names no login")?
            .to_owned(),
        client_id: client_id.to_owned(),
        github: github.to_owned(),
        token,
        refresh_token,
        expires_at,
    })
}

/// The sign-in with a fresh token, renewed with its refresh token when it
/// has expired or is about to.
pub async fn renewed(sign_in: SignIn) -> anyhow::Result<SignIn> {
    let soon = sign_in.expires_at.is_some_and(|at| at <= now() + 60);
    let Some(refresh) = sign_in.refresh_token.clone().filter(|_| soon) else {
        return Ok(sign_in);
    };
    let client = reqwest::Client::new();
    let answer = post(
        &client,
        &format!("{}/login/oauth/access_token", sign_in.github),
        &[
            ("client_id", sign_in.client_id.as_str()),
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh.as_str()),
        ],
    )
    .await?;
    let (token, refresh_token, expires_at) = token_from(&answer)
        .with_context(|| format!("the sign-in could not be renewed: {answer}; run tenir login"))?;
    Ok(SignIn {
        token,
        refresh_token: refresh_token.or(Some(refresh)),
        expires_at,
        ..sign_in
    })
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
