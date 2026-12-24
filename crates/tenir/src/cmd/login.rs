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

/// Keeps the sign-in where only its owner can read it. It is written whole
/// beside the file and moved over it, so that a failure in between leaves
/// the sign-in that was there: a refresh token works once, and the new one
/// must not be lost.
pub fn save(sign_in: &SignIn) -> anyhow::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let path = path()?;
    let dir = path.parent().unwrap_or(std::path::Path::new("."));
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let part = dir.join(format!(".login.json.{}", std::process::id()));
    let _ = std::fs::remove_file(&part);
    let written = (|| -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&part)?;
        file.write_all(serde_json::to_string_pretty(sign_in)?.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&part, &path)
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&part);
        return Err(e).with_context(|| format!("writing {}", path.display()));
    }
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
    /// Where the keeper answers, once Tenir is installed: an address, or
    /// its Service on the cluster.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keeper: Option<Keeper>,
}

/// Where the keeper answers: an address, or its Service on a cluster, which
/// a command reaches through a port-forward of the person's own kubeconfig
/// for as long as it runs.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
pub enum Keeper {
    Address(String),
    Service(KeeperService),
}

/// The keeper's Service, as `kubectl port-forward service/<service>` names
/// it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeeperService {
    /// The kubeconfig's context of the cluster.
    pub context: String,
    pub namespace: String,
    pub service: String,
    pub port: u16,
}

impl std::fmt::Display for Keeper {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Address(address) => f.write_str(address),
            Self::Service(s) => write!(
                f,
                "the Service {}/{} of the context {}, port {}",
                s.namespace, s.service, s.context, s.port
            ),
        }
    }
}

/// The keeper, reached from this shell: its address, and the port-forward
/// that carries it, open until this is dropped.
#[derive(Debug)]
pub struct Reached {
    address: String,
    forward: Option<super::forward::Forward>,
}

impl Reached {
    pub fn address(&self) -> &str {
        &self.address
    }

    /// Why the port-forward cut a connection, when it did.
    pub fn cut(&self) -> Option<String> {
        self.forward
            .as_ref()
            .and_then(super::forward::Forward::last_error)
    }
}

/// What a request that did not reach `keeper` says, with why the
/// port-forward cut it, when it did.
pub fn unreached(keeper: &Keeper, reached: &Reached) -> String {
    let through = reached
        .forward
        .as_ref()
        .map(|f| format!(", through {}", f.target()))
        .unwrap_or_default();
    match reached.cut() {
        Some(why) => {
            format!("reaching the keeper at {keeper}{through}: the port-forward was cut: {why}")
        }
        None => format!("reaching the keeper at {keeper}{through}"),
    }
}

/// Reaches `keeper`: its address as it is, or a port-forward to its Service.
pub async fn reach(keeper: &Keeper) -> anyhow::Result<Reached> {
    match keeper {
        Keeper::Address(address) => Ok(Reached {
            address: address.clone(),
            forward: None,
        }),
        Keeper::Service(s) => {
            let forward = super::forward::open(&s.context, &s.namespace, &s.service, s.port)
                .await
                .with_context(|| format!("a port-forward to the keeper, {keeper}"))?;
            Ok(Reached {
                address: forward.address().to_owned(),
                forward: Some(forward),
            })
        }
    }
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

/// The keeper: the address given, else the context's address or Service. A
/// context without one yet says so; with no context, the port-forward's
/// address.
pub fn keeper(given: Option<&str>) -> anyhow::Result<Keeper> {
    if let Some(given) = given {
        return Ok(Keeper::Address(given.to_owned()));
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
        None => Ok(Keeper::Address(DEFAULT_KEEPER.to_owned())),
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
    let secret = if tenir_api::signin::is_due(&sign_in) {
        secret_for(&sign_in)?
    } else {
        None
    };
    tenir_api::signin::renewed_with(sign_in, secret.as_deref())
        .await
        .map_err(|e| {
            if e.is::<tenir_api::signin::Unreached>() {
                // Signing in anew would not reach GitHub either.
                return e;
            }
            anyhow::anyhow!("{e}; run tenir login, or the onboard step tenir-install")
        })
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

/// Renewals one at a time: a refresh token works once, and the second
/// reader must find the first one's new sign-in in the file.
static RENEWING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The person's sign-in for a command, renewed and kept before it is used
/// when it needed it; without one, how to get one. Every command and every
/// step that needs the token comes here, and nowhere else reads it to use it.
pub async fn identity() -> anyhow::Result<SignIn> {
    let _one_at_a_time = RENEWING.lock().await;
    let Some(sign_in) = load()? else {
        bail!("you are not signed in: run tenir login");
    };
    let fresh = match renewed(sign_in.clone()).await {
        Ok(fresh) => fresh,
        Err(refused) => {
            // Another tenir may have renewed it since: a refresh token works
            // once, so its new sign-in is in the file.
            match load()? {
                Some(kept) if kept != sign_in && !tenir_api::signin::has_ended(&kept) => {
                    return Ok(kept);
                }
                // The renewal came early, and the token still works.
                _ if !tenir_api::signin::has_ended(&sign_in) => return Ok(sign_in),
                _ => return Err(refused),
            }
        }
    };
    if fresh != sign_in {
        save(&fresh).context("the sign-in was renewed, but could not be kept; run tenir login")?;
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

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_context_names_the_keeper_by_its_address_or_its_service() {
        let address: Context =
            serde_json::from_value(json!({ "keeper": "http://127.0.0.1:8080" })).expect("read");
        assert_eq!(
            address.keeper,
            Some(Keeper::Address("http://127.0.0.1:8080".into()))
        );
        let service = json!({
            "keeper": { "context": "kind-lab", "namespace": "tenir-system", "service": "tenir-keeper", "port": 8080 },
        });
        let read: Context = serde_json::from_value(service.clone()).expect("read");
        let Some(Keeper::Service(s)) = &read.keeper else {
            panic!("{:?}", read.keeper);
        };
        assert_eq!((s.context.as_str(), s.port), ("kind-lab", 8080));
        assert_eq!(serde_json::to_value(&read).expect("JSON"), service);
        assert_eq!(
            read.keeper.expect("keeper").to_string(),
            "the Service tenir-system/tenir-keeper of the context kind-lab, port 8080"
        );
    }

    #[tokio::test]
    async fn an_address_is_reached_as_it_is() {
        let keeper = Keeper::Address("http://127.0.0.1:8080".into());
        let reached = reach(&keeper).await.expect("reached");
        assert_eq!(reached.address(), "http://127.0.0.1:8080");
        assert!(reached.cut().is_none());
        assert_eq!(
            unreached(&keeper, &reached),
            "reaching the keeper at http://127.0.0.1:8080"
        );
    }
}
