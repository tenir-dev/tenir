// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir login` signs a person in through the device flow of the `tenir`
//! GitHub App, and `tenir logout` signs them out. The sign-in is kept on the
//! person's machine, readable by them alone, and renewed with its refresh
//! token when it expires. What they may do comes from the charter, by the
//! login GitHub gives.
//!
//! A sign-in belongs to the app of one onboarding, so a machine that knows
//! two clusters can hold two: `login.json` is the current cluster's, and the
//! others are in `sign-ins/`, each under its app's Client ID. One is moved
//! and never copied, since a refresh token works once.
//!
//! Beside the sign-in, `tenir onboard` keeps its context: the cluster, the
//! record repository, Tenir's app's Client ID and the file of its client
//! secret, the `tenir-verify` app's ID, and the keeper's address. Each
//! command takes what its flag and its variable leave out from there, so
//! that nothing has to be exported. The context holds no secret.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context as _, bail};

use super::known::{Clusters, Known};

#[derive(Debug, clap::Args)]
pub struct Login {
    /// The cluster to sign in for, by its name in the record: each
    /// onboarding has an app of its own. Without it, the one that a command
    /// goes to when it names none.
    #[arg(long)]
    pub cluster: Option<String>,
    /// The Client ID of the `tenir` GitHub App. Without it,
    /// TENIR_GITHUB_CLIENT_ID, else the one that `tenir onboard` keeps for
    /// the cluster.
    #[arg(long, value_name = "ID")]
    pub client_id: Option<String>,
    /// GitHub, where the device flow runs.
    #[arg(long, default_value = "https://github.com")]
    pub github: String,
    /// GitHub's API, which names the person.
    #[arg(long, default_value = "https://api.github.com")]
    pub api: String,
}

/// The variable that names the app's Client ID.
const CLIENT_ID: &str = "TENIR_GITHUB_CLIENT_ID";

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

/// Writes a file that only its owner can read. It is written whole beside
/// the file and moved over it, so that a failure in between leaves what was
/// there: a refresh token works once, and the new one must not be lost.
pub fn write_private(path: &Path, what: &impl serde::Serialize) -> anyhow::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let part = dir.join(format!(".{name}.{}", std::process::id()));
    let _ = std::fs::remove_file(&part);
    let written = (|| -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&part)?;
        file.write_all(serde_json::to_string_pretty(what)?.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&part, path)
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&part);
        return Err(e).with_context(|| format!("writing {}", path.display()));
    }
    Ok(())
}

/// The folder of the sign-ins made with the apps of the clusters that are
/// not current.
fn aside_dir() -> anyhow::Result<PathBuf> {
    Ok(path()?.with_file_name("sign-ins"))
}

fn aside(client_id: &str) -> anyhow::Result<PathBuf> {
    // GitHub's are letters, digits and dots; nothing else reaches a path.
    let name: String = client_id
        .chars()
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '.' | '-' | '_' => c,
            _ => '_',
        })
        .collect();
    Ok(aside_dir()?.join(format!("{}.json", name.trim_start_matches('.'))))
}

fn read_sign_in(path: &Path) -> anyhow::Result<Option<SignIn>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(
            serde_json::from_str(&text).with_context(|| format!("reading {}", path.display()))?,
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// The sign-in made with the app `client_id`, wherever it is kept.
fn made_with(client_id: &str) -> anyhow::Result<Option<SignIn>> {
    if let Some(sign_in) = read_sign_in(&path()?)?
        && sign_in.client_id == client_id
    {
        return Ok(Some(sign_in));
    }
    Ok(read_sign_in(&aside(client_id)?)?.filter(|s| s.client_id == client_id))
}

/// Moves the sign-in of `login.json` to its app's own file.
fn put_aside() -> anyhow::Result<()> {
    let main = path()?;
    if let Some(sign_in) = read_sign_in(&main)? {
        super::onboard::private_dir(&aside_dir()?)?;
        let to = aside(&sign_in.client_id)?;
        if main.is_symlink() {
            // Moved to another folder, a relative link would lead nowhere.
            write_private(&to, &sign_in)?;
            std::fs::remove_file(&main).with_context(|| format!("removing {}", main.display()))?;
        } else {
            std::fs::rename(&main, &to).with_context(|| format!("writing {}", to.display()))?;
        }
    }
    Ok(())
}

/// Holds the sign-ins and the current cluster for one command, until it is
/// dropped: two at once could write over each other's sign-in, and each
/// works once. Where the folder's file system has no locks, it goes on
/// without one.
pub fn held() -> anyhow::Result<Option<std::fs::File>> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let lock = path()?.with_file_name(".lock");
    let dir = lock.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&lock)
        .with_context(|| format!("opening {}", lock.display()))?;
    Ok(file.lock().is_ok().then_some(file))
}

/// Keeps a sign-in in the place of its app: `login.json`, where another
/// app's makes way for it, or with `beside` the app's own file, unless it is
/// in `login.json` already.
fn keep(sign_in: &SignIn, beside: bool) -> anyhow::Result<()> {
    let main = path()?;
    let there = read_sign_in(&main).ok().flatten();
    if there.as_ref().map(|s| s.client_id.as_str()) != Some(sign_in.client_id.as_str()) {
        if beside {
            super::onboard::private_dir(&aside_dir()?)?;
            return write_private(&aside(&sign_in.client_id)?, sign_in);
        }
        if there.is_some() {
            put_aside()?;
        }
    }
    write_private(&main, sign_in)?;
    // The one in `login.json` counts; an older one of the app's is spent.
    let _ = std::fs::remove_file(aside(&sign_in.client_id)?);
    Ok(())
}

/// Keeps a sign-in: the current cluster's in `login.json`, and beside it
/// another known cluster's, or with `for_another` one for another record.
fn save(sign_in: &SignIn, for_another: bool) -> anyhow::Result<()> {
    let _held = held()?;
    let clusters = Clusters::read()?;
    let id = sign_in.client_id.as_str();
    let current = clusters
        .current()
        .and_then(|c| c.context.client_id.as_deref());
    let beside = current.is_some_and(|c| c != id) && (for_another || clusters.knows_app(id));
    keep(sign_in, beside)
}

/// Keeps a sign-in that was renewed where the one before it is by now, and
/// nowhere once the person has signed out.
fn save_renewed(sign_in: &SignIn) -> anyhow::Result<()> {
    let _held = held()?;
    if made_with(&sign_in.client_id)?.is_none() {
        return Ok(());
    }
    keep(sign_in, aside(&sign_in.client_id)?.exists())
}

/// Keeps the sign-in that an onboarding's app just made. While another
/// cluster is current, that one's stays where it is.
pub fn save_from_onboarding(sign_in: &SignIn) -> anyhow::Result<()> {
    let _held = held()?;
    let clusters = Clusters::read()?;
    let current = clusters
        .current()
        .and_then(|c| c.context.client_id.as_deref());
    let beside = current.is_some_and(|c| c != sign_in.client_id);
    keep(sign_in, beside)
}

/// Makes `context` the current one, with its sign-in in `login.json`. Each
/// sign-in is found by its app wherever this stops. Whoever calls it has
/// [`held`] them.
pub fn keep_current(context: &Context) -> anyhow::Result<()> {
    let main = path()?;
    if let Some(id) = &context.client_id
        && let Some(there) = read_sign_in(&main)?
        && there.client_id != *id
    {
        put_aside()?;
    }
    save_context(context)?;
    if let Some(id) = &context.client_id
        && !main.exists()
        && made_with(id)?.is_some()
    {
        std::fs::rename(aside(id)?, &main)
            .with_context(|| format!("writing {}", main.display()))?;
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
    /// The cluster, by its name in the record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster: Option<String>,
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
    /// The kubeconfig that holds the context, when it is not the one
    /// `kubectl` would use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kubeconfig: Option<PathBuf>,
    /// The kubeconfig's context of the cluster.
    pub context: String,
    pub namespace: String,
    pub service: String,
    pub port: u16,
}

impl Keeper {
    /// Whether the two are one keeper, wherever its kubeconfig is.
    pub fn is(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Service(one), Self::Service(other)) => {
                (&one.context, &one.namespace, &one.service, one.port)
                    == (&other.context, &other.namespace, &other.service, other.port)
            }
            _ => self == other,
        }
    }

    /// The keeper, through `kubeconfig` when it names none itself.
    pub fn through(mut self, kubeconfig: Option<&Path>) -> Self {
        if let Self::Service(service) = &mut self
            && service.kubeconfig.is_none()
        {
            service.kubeconfig = kubeconfig.map(Path::to_owned);
        }
        self
    }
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
            let forward = super::forward::open(
                s.kubeconfig.as_deref(),
                &s.context,
                &s.namespace,
                &s.service,
                s.port,
            )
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
    let path = context_path()?;
    write_private(&path, context)?;
    Ok(path)
}

/// The sign-in in `login.json`.
pub fn load() -> anyhow::Result<Option<SignIn>> {
    read_sign_in(&path()?)
}

/// Every sign-in on this machine.
pub fn all() -> anyhow::Result<Vec<SignIn>> {
    let mut all: Vec<SignIn> = load()?.into_iter().collect();
    for file in aside_files()? {
        all.extend(read_sign_in(&file)?);
    }
    Ok(all)
}

fn aside_files() -> anyhow::Result<Vec<PathBuf>> {
    let dir = aside_dir()?;
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", dir.display())),
    };
    Ok(entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect())
}

/// Whose sign-in a command needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Whose {
    /// The one a command has when it names no cluster.
    Current,
    /// The one for a record that is no cluster's this machine knows, such as
    /// one that was set up by hand.
    Unknown,
    /// The one made with this app, for the cluster named.
    App { client_id: String, cluster: String },
}

impl Whose {
    /// The one for a cluster this machine knows.
    pub fn of(known: &Known) -> Self {
        match (&known.context.client_id, &known.cluster) {
            (Some(client_id), Some(cluster)) => Self::of_onboarding(cluster, client_id),
            _ => Self::Current,
        }
    }

    /// The one for the cluster that an onboarding makes, with its app
    /// `client_id`, whether that cluster is current by now or not.
    pub fn of_onboarding(cluster: &str, client_id: &str) -> Self {
        Self::App {
            client_id: client_id.to_owned(),
            cluster: cluster.to_owned(),
        }
    }

    /// The sign-in, as it is kept.
    pub fn load(&self) -> anyhow::Result<Option<SignIn>> {
        let client_id = match self {
            Self::Unknown => {
                // The shell that names such a record names its app too.
                let Some(client_id) = super::known::variable(CLIENT_ID) else {
                    return Self::Current.load();
                };
                if let Some(own) = made_with(&client_id)? {
                    return Ok(Some(own));
                }
                let clusters = Clusters::read()?;
                return Ok(load()?.filter(|s| !clusters.knows_app(&s.client_id)));
            }
            Self::App { client_id, cluster } => {
                if let Some(own) = made_with(client_id)? {
                    return Ok(Some(own));
                }
                // The current cluster's app may be another by now than the
                // one this machine was told of.
                let clusters = Clusters::read()?;
                return Ok(load()?.filter(|s| {
                    clusters.is_current(cluster) && !clusters.knows_app(&s.client_id)
                }));
            }
            Self::Current => {
                let there = load()?;
                let clusters = Clusters::read()?;
                let own = clusters
                    .current()
                    .and_then(|c| c.context.client_id.as_deref());
                // One made with another app is the person's own choice,
                // unless it is another cluster's.
                match (&there, own) {
                    (Some(s), Some(own))
                        if s.client_id != own && clusters.knows_app(&s.client_id) =>
                    {
                        own.to_owned()
                    }
                    (None, Some(own)) => own.to_owned(),
                    _ => return Ok(there),
                }
            }
        };
        made_with(&client_id)
    }

    /// The command that signs the person in for it.
    pub fn sign_in_with(&self) -> String {
        match self {
            Self::Current | Self::Unknown => "tenir login".to_owned(),
            Self::App { cluster, .. } => format!("tenir login --cluster {cluster}"),
        }
    }

    /// For a `repository` that could not be read, that its app may be
    /// another than the one that the sign-in used was made with: a known
    /// cluster's, since the shell names none.
    pub fn may_be_another_s(&self, repository: &str) -> Option<String> {
        if *self != Self::Unknown || super::known::variable(CLIENT_ID).is_some() {
            return None;
        }
        let used = self.load().ok().flatten()?;
        let clusters = Clusters::read().ok()?;
        let of = clusters
            .all()
            .find(|k| k.context.client_id.as_ref() == Some(&used.client_id))?;
        Some(format!(
            "{repository} was asked for with your sign-in for {}; when it has a tenir app of its own, set {CLIENT_ID} to that app's Client ID and run tenir login, which leaves the other sign-in as it is",
            of.words()
        ))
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
/// file, when this machine knows the app that made the sign-in.
async fn renewed(sign_in: SignIn, whose: &Whose) -> anyhow::Result<SignIn> {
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
            anyhow::anyhow!(
                "{e}; run {}, or the onboard step tenir-install",
                whose.sign_in_with()
            )
        })
}

/// The client secret of the app that made `sign_in`, from the file that a
/// known cluster's context names; never kept anywhere else.
fn secret_for(sign_in: &SignIn) -> anyhow::Result<Option<String>> {
    let clusters = Clusters::read()?;
    let Some(file) = clusters.secret_file(&sign_in.client_id) else {
        return Ok(None);
    };
    let secret = std::fs::read_to_string(file)
        .with_context(|| format!("reading the client secret's file {}", file.display()))?;
    Ok(Some(secret.trim().to_owned()))
}

/// Renewals one at a time: a refresh token works once, and the second
/// reader must find the first one's new sign-in in the file.
static RENEWING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The person's sign-in for a command, renewed and kept before it is used
/// when it needed it; without one, how to get one. Every command and every
/// step that needs the token comes here, and nowhere else reads it to use it.
pub async fn identity(whose: &Whose) -> anyhow::Result<SignIn> {
    let _one_at_a_time = RENEWING.lock().await;
    let Some(sign_in) = whose.load()? else {
        match whose {
            Whose::Unknown if super::known::variable(CLIENT_ID).is_some() => bail!(
                "you are not signed in through the app that {CLIENT_ID} names: run tenir login"
            ),
            Whose::Current | Whose::Unknown => bail!("you are not signed in: run tenir login"),
            Whose::App { cluster, .. } => {
                bail!(
                    "you are not signed in for {cluster}: run {}",
                    whose.sign_in_with()
                )
            }
        }
    };
    let fresh = match renewed(sign_in.clone(), whose).await {
        Ok(fresh) => fresh,
        Err(refused) => {
            // Another tenir may have renewed it since: a refresh token works
            // once, so its new sign-in is in the file.
            match whose.load()? {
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
        save_renewed(&fresh).with_context(|| {
            format!(
                "the sign-in was renewed, but could not be kept; run {}",
                whose.sign_in_with()
            )
        })?;
    }
    Ok(fresh)
}

pub fn run(args: &Login) -> anyhow::Result<ExitCode> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    let clusters = Clusters::read()?;
    let of = match &args.cluster {
        Some(cluster) => Some(clusters.named(cluster)?),
        None => clusters.current(),
    };
    let its = of.and_then(|k| k.context.client_id.clone());
    let mut for_another = false;
    let client_id = match (&args.cluster, args.client_id.clone()) {
        (Some(cluster), Some(given)) => match its {
            // Its commands would go on with the sign-in of the app they know.
            Some(its) if its != given => bail!(
                "{cluster}'s app is {its}, as this machine knows it, and its commands would not use a sign-in through {given}: leave out --client-id to sign in for {cluster}, or --cluster to sign in through {given}"
            ),
            _ => given,
        },
        (None, Some(given)) => given,
        (Some(cluster), None) => its.with_context(|| {
            format!("this machine does not know the app that signs people in on {cluster}: --client-id names its Client ID")
        })?,
        (None, None) => match super::known::variable(CLIENT_ID) {
            Some(named) => {
                // With the record that the shell names beside it.
                for_another = super::known::variable(super::on::RECORD).is_some_and(|record| {
                    !of.and_then(|k| k.context.record.as_deref())
                        .is_some_and(|its| its.eq_ignore_ascii_case(record.trim()))
                });
                named
            }
            None => its
                .context("--client-id or TENIR_GITHUB_CLIENT_ID names the tenir app's Client ID")?,
        },
    };
    let sign_in = runtime.block_on(device_flow(
        &args.github,
        &args.api,
        &client_id,
        |page, code| {
            println!("Open {page} and enter {code}.");
        },
    ))?;
    save(&sign_in, for_another)?;
    let on: Vec<&str> = clusters
        .all()
        .filter(|k| k.context.client_id.as_deref() == Some(client_id.as_str()))
        .filter_map(|k| k.cluster.as_deref())
        .collect();
    if on.is_empty() {
        println!("Signed in as {}.", sign_in.login);
    } else {
        println!("Signed in as {}, for {}.", sign_in.login, on.join(" and "));
    }
    Ok(ExitCode::SUCCESS)
}

#[derive(Debug, clap::Args)]
pub struct Logout {
    /// The cluster to sign out of. Without it, every one.
    #[arg(long)]
    pub cluster: Option<String>,
}

pub fn logout(args: &Logout) -> anyhow::Result<ExitCode> {
    // A renewal under way would keep the sign-in again.
    let _held = held()?;
    // Clusters of one record share its app, and so a sign-in.
    let mut of = Vec::new();
    let files = match &args.cluster {
        None => {
            let mut files = aside_files()?;
            files.push(path()?);
            files
        }
        Some(cluster) => {
            let clusters = Clusters::read()?;
            let client_id = clusters.named(cluster)?.context.client_id.clone();
            of = clusters
                .all()
                .filter(|k| client_id.is_some() && k.context.client_id == client_id)
                .filter_map(|k| k.cluster.clone())
                .collect();
            // The current cluster's commands go on with one through an app
            // that this machine does not know: see `Whose::load`.
            let is_current = clusters
                .current()
                .is_some_and(|c| c.context.client_id == client_id);
            let mut files = Vec::new();
            if let Some(there) = load()?
                && (client_id.as_ref() == Some(&there.client_id)
                    || (is_current && !clusters.knows_app(&there.client_id)))
            {
                files.push(path()?);
            }
            if let Some(own) = &client_id {
                files.push(aside(own)?);
            }
            files
        }
    };
    let mut out = false;
    for file in files {
        match std::fs::remove_file(&file) {
            Ok(()) => out = true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("removing {}", file.display())),
        }
    }
    println!(
        "{}",
        match (&args.cluster, out) {
            (None, true) => "Signed out.".to_owned(),
            (None, false) => "You were not signed in.".to_owned(),
            (Some(cluster), true) if of.len() < 2 => format!("Signed out of {cluster}."),
            (Some(_), true) => format!("Signed out of {}, which share one app.", of.join(" and ")),
            (Some(cluster), false) => format!("You were not signed in for {cluster}."),
        }
    );
    Ok(ExitCode::SUCCESS)
}

/// `tenir whoami`: who this machine is signed in as, renewing the sign-in
/// when it has expired, which clusters it knows, and where a command goes
/// that names none.
pub fn whoami() -> anyhow::Result<ExitCode> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    let whose = Clusters::read()?
        .current()
        .map_or(Whose::Current, Whose::of);
    let signed_in = runtime.block_on(identity(&whose));
    if let Ok(sign_in) = &signed_in {
        println!("Signed in as {}.", sign_in.login);
    }
    // The clusters are listed for someone who is not signed in too.
    let clusters = Clusters::read()?;
    print!("{}", listed(&clusters)?);
    signed_in?;
    Ok(ExitCode::SUCCESS)
}

/// The clusters this machine knows, and where a command goes that names
/// none.
fn listed(clusters: &Clusters) -> anyhow::Result<String> {
    use std::fmt::Write as _;
    let mut out = String::new();
    let mut rows = vec![
        ["CLUSTER", "RECORD", "KEEPER", "SIGNED IN"]
            .map(str::to_owned)
            .to_vec(),
    ];
    for known in clusters.all() {
        let whose = Whose::of(known);
        rows.push(vec![
            known.cluster.clone().unwrap_or_else(|| "-".to_owned()),
            known
                .context
                .record
                .clone()
                .unwrap_or_else(|| "-".to_owned()),
            match (&known.context.keeper, known.taken_off) {
                (Some(Keeper::Address(address)), _) => address.clone(),
                (Some(Keeper::Service(s)), _) => format!("through the context {}", s.context),
                (None, Some(_)) => "Tenir was taken off".to_owned(),
                (None, None) => "not installed yet".to_owned(),
            },
            whose.load()?.map_or_else(
                || format!("no: {}", whose.sign_in_with()),
                |s| format!("as {}", s.login),
            ),
        ]);
    }
    match clusters.current() {
        Some(current) => {
            let _ = writeln!(
                out,
                "A command that names no cluster goes to {}.",
                current.words()
            );
        }
        None if rows.len() > 1 => out.push_str(
            "A command needs --cluster: this machine has no cluster of its own yet, and tenir use names one.\n",
        ),
        None => out.push_str("This machine knows no cluster yet: tenir onboard sets one up.\n"),
    }
    for line in super::known::variables() {
        let _ = writeln!(out, "{line}");
    }
    if rows.len() > 1 {
        out.push('\n');
        super::status::table(&mut out, &rows);
    }
    Ok(out)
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
