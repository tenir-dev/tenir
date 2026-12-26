// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir onboard`: from a signed-in `gh`, a context of the person's
//! kubeconfig and a registry of theirs to a task that Tenir keeps on that
//! cluster, behind the real gate. It creates no cluster and no registry.
//!
//! `tenir onboard discover` runs three probes together, GitHub, the
//! cluster and the registry, which only read: it changes nothing on the
//! machine, the cluster or GitHub, and writes no state. From their findings
//! and the state it prints the plan, the ordered steps to "kept".
//! `tenir onboard` runs the plan's steps in order, from where the state says
//! it stopped, and records each one as it ends.

mod approve;
mod apps;
mod cluster;
mod credentials;
mod down;
mod exec;
mod finding;
mod gate;
mod gh;
mod github;
mod guide;
mod images;

pub(crate) use images::{Held, Unread};
mod install;
mod job;
mod kept;
mod next;
mod plan;
mod pulls;
mod record;
mod registry;
mod run;
mod sample;

#[cfg(test)]
pub(crate) use cluster::gpus_finding;
pub(crate) use sample::append_here as sample_here;
mod shown;
mod state;

pub(crate) use state::{KnownState, known_states, private_dir};

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use super::for_models::{self, Given, GpuArgs, Purpose};
use super::preflight;
use anyhow::{Context, bail};
use serde::Serialize;
use tenir_packs::mirror;
use tenir_record::charter::{
    DatabaseVolume, ImageCredentialProvider, RegistryUse, SnapshotSettings, SnapshotStorage,
};
use tenir_record::name::Name;
use tenir_record::values::{ImageRef, Login, RegistryPath};

use finding::{Finding, FixBy, Probe, Status};
use plan::{By, Chosen, Plan, StepId};
use state::{State, Store};

#[derive(Debug, clap::Args)]
pub struct Onboard {
    #[command(subcommand)]
    pub command: Option<Command>,
    #[command(flatten)]
    pub options: Options,
}

#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// Read GitHub, the cluster and the registry, and print
    /// what is there and the plan to "kept". It changes nothing.
    Discover,
    /// Take Tenir off the cluster, and say what was removed, what stays and
    /// whether it is ready. The platform Tenir built, the registry and the
    /// record stay. It asks first, unless `--yes`.
    Down,
    /// The step to do now: what it is, who does it, the command, why, and
    /// what waits on you first. It changes nothing.
    Next,
    /// Every step to "kept", done or not, and the next one. It changes
    /// nothing.
    Status,
    /// Print what a coding agent follows to onboard you: the commands it
    /// runs, what it asks you, and the rules it keeps. It changes nothing.
    Guide,
}

#[derive(Debug, Clone, clap::Args)]
pub struct Options {
    /// The cluster's name in the record. Default: the one being onboarded
    /// on this machine, or `tenir`.
    #[arg(long, global = true)]
    pub cluster: Option<String>,
    /// The context of your kubeconfig that Tenir is installed through: any
    /// cluster you may install on, such as a GKE cluster, k3s, or kind on
    /// your laptop. Tenir creates no cluster. Default: the one chosen
    /// before, or the kubeconfig's current context.
    #[arg(long, global = true)]
    pub context: Option<String>,
    /// What the cluster is for: `tasks`, which end with a sample task that
    /// Tenir keeps, or `models` on its GPUs, which end with the line that
    /// declares a first one. Default: the one chosen before, or `tasks`; a
    /// cluster with GPU nodes is asked about once, in a terminal alone.
    #[arg(long = "for", global = true, value_enum, value_name = "WHAT")]
    pub purpose: Option<Purpose>,
    /// The kubeconfig that holds the context. Default: $KUBECONFIG, or
    /// ~/.kube/config, as kubectl reads them.
    #[arg(long, global = true, value_name = "FILE")]
    pub kubeconfig: Option<PathBuf>,
    /// The record's owner: your GitHub account or an organisation you own.
    /// Default: the first of them whose plan has rulesets on private
    /// repositories, your account first.
    #[arg(long, global = true)]
    pub owner: Option<String>,
    /// The record repository on GitHub, which onboarding makes: its name, or
    /// its owner and its name. Default: `tenir-record`.
    #[arg(long, global = true, value_name = "OWNER/NAME", alias = "repository")]
    pub record: Option<String>,
    /// The first team, which the sample task is for. Default: `growth`.
    #[arg(long, global = true)]
    pub team: Option<String>,
    /// The registry path Tenir pushes the images it builds to, the teams'
    /// wrapped images and the sample's, such as
    /// `registry.example.com/acme/agents`: one you run or rent, which the
    /// cluster's pods can reach. Default: the one chosen before.
    #[arg(long, global = true)]
    pub registry: Option<String>,
    /// A registry path that every pack image is pulled from, under the
    /// digest the release pins, such as `registry.example.com/acme/mirror`.
    /// You copy the images in, with `tenir copy-images --to` if you like;
    /// onboarding checks that they are there. Without it, each image is
    /// pulled from where the release pins it. Default: the one chosen before.
    #[arg(long, global = true, value_name = "PATH")]
    pub mirror: Option<String>,
    /// The Secret you made in Tenir's namespace, of type
    /// `kubernetes.io/dockerconfigjson`, that the keeper's Jobs push to the
    /// registry with. Tenir checks that it is there and never reads it.
    /// Default: the one chosen before, or `tenir-registry-push`.
    #[arg(long, global = true, value_name = "NAME")]
    pub push_secret: Option<String>,
    /// A Secret of the same kind that the keeper reads the registry with.
    /// Without it, the push Secret. Default: the one chosen before.
    #[arg(long, global = true, value_name = "NAME")]
    pub read_secret: Option<String>,
    /// A Secret of the same kind that Tenir's service accounts name for
    /// kubelet's pulls. Agent Substrate's atelet never reads it: the tasks'
    /// images are pulled through the nodes' image credential provider, or
    /// anonymously. Default: the one chosen before.
    #[arg(long, global = true, value_name = "NAME")]
    pub pull_secret: Option<String>,
    /// Where the cluster's pods reach the registry when not at its own
    /// name, such as `http://registry.internal:5000` for a registry this
    /// machine reaches at `localhost:5021`: the keeper and its Jobs read and
    /// push there, and the images keep the registry's own name. A bare
    /// `<host>:<port>` is reached over https. Given for this run alone.
    #[arg(long, global = true, value_name = "URL")]
    pub registry_endpoint: Option<String>,
    /// One of Agent Substrate's storage settings, KEY=VALUE, under the
    /// installer's own name: `storage.snapshotLocation`, which is needed,
    /// such as `s3://acme-snapshots/`, the other
    /// `storage.*` settings, and `gcp.projectID`. The charter passes them on
    /// in `snapshotStorage`. Repeat it for each. Default: the ones chosen
    /// before.
    #[arg(long = "snapshot-setting", global = true, value_name = "KEY=VALUE")]
    pub snapshot_setting: Vec<String>,
    /// One variable of the object-store plugin's environment, NAME=VALUE,
    /// such as `ATE_STORAGE_BACKEND=s3`. Without any, the plugin's default
    /// backend. Repeat it for each. Default: the ones chosen before.
    #[arg(long = "snapshot-plugin-env", global = true, value_name = "NAME=VALUE")]
    pub snapshot_plugin_env: Vec<String>,
    /// A Secret you make in ate-system, whose keys become the plugin's
    /// environment too, such as an S3 store's `AWS_ACCESS_KEY_ID` and
    /// `AWS_SECRET_ACCESS_KEY`. The step `preflight` says how to make it and
    /// waits until it is there; Tenir never reads it. Default: the one
    /// chosen before.
    #[arg(long, global = true, value_name = "NAME")]
    pub snapshot_secret: Option<String>,
    /// The config file of the image credential provider on the cluster's
    /// nodes, as an absolute path there. Needed when the nodes must sign in
    /// to your registry to pull from it: Agent Substrate pulls sandbox
    /// images with it, or anonymously without it. The charter names it in
    /// `imageCredentialProvider`. Default: the one chosen before.
    #[arg(
        long,
        global = true,
        value_name = "PATH",
        requires = "image_credential_provider_bin_dir"
    )]
    pub image_credential_provider_config: Option<String>,
    /// The folder of the image credential provider's plugins on the
    /// cluster's nodes, as an absolute path there. Default: the one chosen
    /// before.
    #[arg(
        long,
        global = true,
        value_name = "PATH",
        requires = "image_credential_provider_config"
    )]
    pub image_credential_provider_bin_dir: Option<String>,
    /// The size of Agent Substrate's database volume, such as 100Gi: a
    /// cloud's disk quota must allow it. Preflight tells it, and the charter
    /// names it in `databaseVolume`. Default: the one chosen before, or
    /// 500Gi.
    #[arg(long, global = true, value_name = "SIZE")]
    pub database_volume_size: Option<String>,
    /// The StorageClass that Agent Substrate's database volume is made
    /// from: preflight checks that the cluster has it, and the charter names
    /// it in `databaseVolume`. Default: the one chosen before, or the
    /// cluster's default.
    #[arg(long, global = true, value_name = "CLASS")]
    pub database_storage_class: Option<String>,
    #[command(flatten)]
    pub gpu: GpuArgs,
    /// The repository Tenir's own image is pulled from, under this
    /// release's tag: the step `gate` names it to the gate's workflow, and
    /// the step `images` pins Tenir's image from it, by its digest. Another
    /// one serves a build of Tenir published before its release. Default:
    /// ghcr.io/tenir-dev/tenir.
    #[arg(
        long,
        global = true,
        env = "TENIR_IMAGE_REPOSITORY",
        value_name = "REPOSITORY"
    )]
    pub image_repository: Option<String>,
    /// Where the step `sample` reaches a registry when not at its own name,
    /// `<registry>=<url>`, such as a mirror of the base image's:
    /// `docker.io=https://mirror.example.com`.
    #[arg(
        long,
        global = true,
        hide = true,
        env = "TENIR_SAMPLE_ENDPOINTS",
        value_delimiter = ',',
        value_name = "REGISTRY=URL"
    )]
    pub sample_endpoint: Vec<tenir_oci::Endpoint>,
    /// Agree beforehand to what onboarding asks before its first change on
    /// each side: installing Tenir on the cluster, and taking it off with
    /// `down`; creating the record repository on GitHub, and its gate. It
    /// gives none of the approvals that `--approve` names. Pass it only on
    /// the person's word.
    #[arg(long, global = true)]
    pub yes: bool,
    /// Approve beforehand, in your name as ops, what onboarding otherwise
    /// asks once its pull request is there: `build`, the platform's first
    /// build, and `placement`, the sample task's placement, such as
    /// `--approve build,placement`. Each goes to Tenir's own pull request of
    /// that kind alone, when all its files are under `platform/<cluster>/`
    /// or `changelog/<cluster>/`. The undo of a failed build is always
    /// asked. Pass it only on the person's word.
    #[arg(
        long,
        global = true,
        value_enum,
        value_delimiter = ',',
        value_name = "WHAT"
    )]
    pub approve: Vec<run::Approval>,
    /// GitHub's API.
    #[arg(long, global = true, default_value = "https://api.github.com")]
    pub api: String,
    /// GitHub, whose pages make and install the two apps.
    #[arg(long, global = true, default_value = "https://github.com")]
    pub github: String,
    /// Run the steps up to this one, and stop once it is done, such as
    /// `record`.
    #[arg(long, global = true, value_name = "STEP", alias = "until")]
    pub stop_after: Option<String>,
    /// Print JSON.
    #[arg(long, global = true)]
    pub json: bool,
}

impl Options {
    /// The options with the owner that `--record` names beside the record's
    /// name in its own place.
    fn with_owner_apart(&self) -> anyhow::Result<Self> {
        let mut options = self.clone();
        let Some(given) = &self.record else {
            return Ok(options);
        };
        if !given.contains('/') {
            return Ok(options);
        }
        let whole = crate::cmd::on::repository(given)?;
        let (owner, name) = whole.split_once('/').unwrap_or_default();
        if let Some(other) = self
            .owner
            .as_ref()
            .filter(|o| !o.eq_ignore_ascii_case(owner))
        {
            bail!("--record {given} names the owner {owner}, and --owner names {other}");
        }
        options.owner = Some(owner.to_owned());
        options.record = Some(name.to_owned());
        Ok(options)
    }
}

/// Exits with 0 once done, 1 when something failed, and 2 when it waits on
/// the person, so that an agent knows which: an error is told on the
/// standard error, through the secret filter, and exits with 1.
pub fn run(args: &Onboard) -> anyhow::Result<ExitCode> {
    // A panic is told as an error is, through the secret filter.
    std::panic::set_hook(Box::new(|info| {
        eprintln!("tenir: {}", shown::shown(&info.to_string()));
    }));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    let options = match args.options.with_owner_apart() {
        Ok(options) => options,
        Err(e) => {
            tell_error(&format!("{e:#}"));
            return Ok(failed());
        }
    };
    if let Err(e) = for_models::open(options.purpose.unwrap_or_default()) {
        tell_error(&format!("{e:#}"));
        return Ok(failed());
    }
    let ran = match args.command {
        Some(Command::Discover) => runtime.block_on(discover(&options)),
        Some(Command::Down) => runtime.block_on(down::down(&options)),
        Some(Command::Next) => runtime.block_on(next::next(&options)),
        Some(Command::Status) => runtime.block_on(next::status(&options)),
        Some(Command::Guide) => {
            guide::print();
            Ok(ExitCode::SUCCESS)
        }
        None => runtime.block_on(go(&options)),
    };
    Ok(ran.unwrap_or_else(|e| {
        tell_error(&format!("{e:#}"));
        failed()
    }))
}

/// Tells an error on the standard error, through the secret filter.
fn tell_error(why: &str) {
    eprintln!("tenir: {}", shown::shown(why));
}

/// Something failed.
fn failed() -> ExitCode {
    ExitCode::from(super::exit::FAILED)
}

/// The run waits on the person: an answer, a click, or a fix of theirs.
fn waits() -> ExitCode {
    ExitCode::from(super::exit::WAITS)
}

/// The command that goes on with this onboarding: it names the cluster on a
/// machine that has onboarded another.
fn again(resolved: &Resolved) -> String {
    let another = resolved
        .store
        .clusters()
        .is_ok_and(|all| all.iter().any(|c| *c != resolved.cluster));
    if another {
        format!("tenir onboard --cluster {}", resolved.cluster)
    } else {
        "tenir onboard".to_owned()
    }
}

/// What the person chose, the state, and where it is kept.
struct Resolved {
    store: Store,
    cluster: String,
    /// The clusters with a state, when there is more than one and none was named.
    others: Vec<String>,
    /// The state, with the choices that the flags change undone.
    state: Option<State>,
    /// What the cluster is for: given, or kept; `None` until one is.
    purpose: Option<Purpose>,
    /// What the person said of its GPUs: given, or kept.
    given: Given,
    owner: Option<String>,
    repository: String,
    team: String,
    /// The kubeconfig's context: given or kept; else discovery's default.
    context: Option<String>,
    kubeconfig: Option<PathBuf>,
    registry: Option<String>,
    /// The mirror and the registry's Secrets, by their names: given, or kept.
    registry_names: state::RegistryNames,
    /// Agent Substrate's storage settings for snapshots: given, or kept.
    snapshot: Option<SnapshotSettings>,
    /// The nodes' image credential provider: given, or kept.
    image_credential_provider: Option<ImageCredentialProvider>,
    /// The volume of Agent Substrate's database: given, or kept.
    database_volume: Option<DatabaseVolume>,
    /// Where Tenir's own image comes from: given, kept, or tenir-dev's.
    image_repository: String,
    /// Where the cluster's pods reach the registry, given for this run.
    registry_endpoint: Option<tenir_oci::wrap::Endpoint>,
}

/// Where the cluster's pods reach `registry`, from `--registry-endpoint`:
/// `http://<host>:<port>`, `https://<host>:<port>`, or a bare
/// `<host>:<port>`, reached over https.
fn registry_endpoint(registry: &str, given: &str) -> anyhow::Result<tenir_oci::wrap::Endpoint> {
    let url = if given.contains("://") {
        given.to_owned()
    } else {
        format!("https://{given}")
    };
    format!("{}={url}", credentials::host(registry))
        .parse()
        .map_err(|_| {
            anyhow::anyhow!(
                "--registry-endpoint {given:?} is not <host>:<port>, http://<host>:<port> or https://<host>:<port>"
            )
        })
}

/// The mirror and the registry's Secrets that the flags name, each one not
/// given as it was `kept`.
fn given_names(options: &Options, kept: &state::RegistryNames) -> state::RegistryNames {
    let or = |given: &Option<String>, kept: &Option<String>| given.clone().or_else(|| kept.clone());
    state::RegistryNames {
        mirror: or(&options.mirror, &kept.mirror).map(|m| m.trim_end_matches('/').to_owned()),
        push_secret: or(&options.push_secret, &kept.push_secret),
        read_secret: or(&options.read_secret, &kept.read_secret),
        pull_secret: or(&options.pull_secret, &kept.pull_secret),
    }
}

/// Agent Substrate's storage settings for snapshots that the flags give.
fn given_storage(options: &Options) -> anyhow::Result<Option<SnapshotSettings>> {
    super::snapshot_storage::storage(
        &options.snapshot_setting,
        &options.snapshot_plugin_env,
        options.snapshot_secret.as_deref(),
    )
}

/// What to do instead of the bucket and keys' file that a state of 0.8.0 or 0.8.1
/// kept: make the Secret of the keys, then give Agent Substrate's settings.
fn legacy_bucket_message(
    old: &state::LegacyBucket,
    context: Option<&str>,
    kubeconfig: Option<&Path>,
) -> String {
    let kubeconfig = kubeconfig.map(|p| p.display().to_string());
    format!(
        "the state of an earlier tenir onboard keeps the bucket {bucket} at {endpoint} and its keys' file {keys}, which this release no longer reads: Tenir writes no Secret for the snapshot store. Make the Secret of its keys yourself, then give Agent Substrate's settings for it, with the new flags. kubectl takes the file as plain NAME=value lines: it keeps quotes in a value and refuses a line that starts with export, which that file may hold, so write it so first:\n{commands}\ntenir onboard --snapshot-setting storage.snapshotLocation=s3://{bucket}/ --snapshot-setting storage.bucketName={bucket} --snapshot-plugin-env ATE_STORAGE_BACKEND=s3 --snapshot-plugin-env AWS_ENDPOINT_URL={endpoint} --snapshot-plugin-env AWS_REGION={region} --snapshot-plugin-env AWS_S3_USE_PATH_STYLE=true --snapshot-secret snapshot-keys",
        bucket = old.bucket,
        endpoint = old.endpoint,
        region = old.region,
        keys = old.keys.display(),
        commands = super::snapshot_storage::secret_commands(
            "snapshot-keys",
            context,
            kubeconfig.as_deref(),
            Some(&old.keys),
        ),
    )
}

/// The nodes' image credential provider that the flags name.
fn given_provider(options: &Options) -> anyhow::Result<Option<ImageCredentialProvider>> {
    super::init::image_credential_provider(
        options.image_credential_provider_config.as_deref(),
        options.image_credential_provider_bin_dir.as_deref(),
    )
}

/// The volume of Agent Substrate's database that the flags name, each
/// flag not given as it was `kept`.
fn given_volume(
    options: &Options,
    kept: Option<&DatabaseVolume>,
) -> anyhow::Result<Option<DatabaseVolume>> {
    let given = super::init::database_volume(
        options.database_volume_size.as_deref(),
        options.database_storage_class.as_deref(),
    )?;
    Ok(match (given, kept) {
        (Some(given), Some(kept)) => Some(DatabaseVolume {
            size: given.size.or_else(|| kept.size.clone()),
            storage_class: given.storage_class.or_else(|| kept.storage_class.clone()),
        }),
        (given, _) => given,
    })
}

/// A repository of Tenir's image, as `--image-repository` takes it: the
/// repository alone, without a tag or a digest.
fn image_repository(given: &str) -> anyhow::Result<&str> {
    let repository = given.trim_end_matches('/');
    let tagged = repository
        .rsplit_once('/')
        .is_some_and(|(_, last)| last.contains(':'));
    if tagged || repository.contains('@') {
        bail!(
            "--image-repository {repository:?} names an image; give its repository alone, such as {}",
            mirror::TENIR_REPOSITORY
        );
    }
    let named = ImageRef::parse(&format!("{repository}:tag"))
        .map_err(|e| anyhow::anyhow!("--image-repository: {e}"))?;
    if named.name() != repository {
        bail!(
            "--image-repository {repository:?} is not a repository, such as {}",
            mirror::TENIR_REPOSITORY
        );
    }
    Ok(repository)
}

fn resolve(options: &Options) -> anyhow::Result<Resolved> {
    let store = Store::beside_login()?;
    if let Some(cluster) = &options.cluster {
        Name::new(cluster).context("--cluster")?;
    }
    if let Some(team) = &options.team {
        Name::new(team).context("--team")?;
    }
    if let Some(owner) = &options.owner {
        Login::parse(owner).map_err(|e| anyhow::anyhow!("--owner: {e}"))?;
    }
    if let Some(repository) = &options.record {
        repository_name(repository).context("--record")?;
    }
    if let Some(registry) = &options.registry {
        RegistryPath::parse(registry).map_err(|e| anyhow::anyhow!("--registry: {e}"))?;
    }
    let given_repository = options
        .image_repository
        .as_deref()
        .map(image_repository)
        .transpose()?;
    let under_way = store.clusters()?;
    let (cluster, others) = match (&options.cluster, under_way.as_slice()) {
        (Some(cluster), _) => (cluster.clone(), Vec::new()),
        (None, []) => (plan::DEFAULT_CLUSTER.to_owned(), Vec::new()),
        (None, [one]) => (one.clone(), Vec::new()),
        (None, many) => (goes_on(&store, many)?, many.to_vec()),
    };
    let mut state = store.load(&cluster)?;
    // The secrets kept beside the state, hidden from here on in all that is shown.
    shown::hold_kept(state.as_ref());
    // Each name given is held to its shape before any step, and before it
    // is weighed against what the state keeps.
    if let Some(registry) = options
        .registry
        .as_ref()
        .or(state.as_ref().and_then(|s| s.chosen.registry.as_ref()))
    {
        given_names(options, &state::RegistryNames::default()).registry(registry)?;
    }
    if let Some(state) = &mut state {
        revise(state, options)?;
    }
    let kept = state.as_ref().map(|s| s.chosen.clone()).unwrap_or_default();
    let registry_names = given_names(options, &kept.registry_names);
    if let Some(registry) = options.registry.as_ref().or(kept.registry.as_ref()) {
        // Each name is held to its shape before any step.
        registry_names.registry(registry)?;
    } else if let Some(flag) = [
        (options.mirror.is_some(), "--mirror"),
        (options.push_secret.is_some(), "--push-secret"),
        (options.read_secret.is_some(), "--read-secret"),
        (options.pull_secret.is_some(), "--pull-secret"),
    ]
    .iter()
    .find_map(|(given, flag)| given.then_some(*flag))
    {
        bail!("{flag} goes with --registry, the registry Tenir pushes wrapped images to");
    }
    // A record written without a word of what it is for is for tasks.
    let written = state.as_ref().is_some_and(|s| s.is_done(StepId::Record));
    let purpose = options
        .purpose
        .or(kept.purpose)
        .or(written.then_some(Purpose::Tasks));
    let mut kept = kept;
    let given = if purpose == Some(Purpose::Models) {
        if given_storage(options)?.is_some()
            || given_provider(options)?.is_some()
            || given_volume(options, None)?.is_some()
        {
            bail!("{}", for_models::OF_TASKS);
        }
        // What was chosen for tasks before.
        kept.snapshot_storage = None;
        kept.snapshot = None;
        kept.image_credential_provider = None;
        kept.database_volume = None;
        let team = options.team.as_ref().or(kept.team.as_ref());
        for_models::team_fits(team.map_or(plan::DEFAULT_TEAM, String::as_str))?;
        Given::of(&options.gpu, &kept.gpus)?
    } else if options.gpu == GpuArgs::default() {
        Given::default()
    } else {
        bail!("{}", for_models::OF_MODELS);
    };
    let snapshot = given_storage(options)?.or(kept.snapshot_storage.clone());
    // A state of 0.8.0 or 0.8.1 kept a bucket and its keys' file, which this release
    // no longer reads. Before the record, the settings replace it; after,
    // the charter names that bucket, and the step install checks its Secret.
    if let Some(old) = &kept.snapshot
        && snapshot.is_none()
        && !state.as_ref().is_some_and(|s| s.is_done(StepId::Record))
    {
        bail!(
            "{}",
            legacy_bucket_message(
                old,
                options.context.as_deref().or(kept.context.as_deref()),
                options.kubeconfig.as_deref().or(kept.kubeconfig.as_deref())
            )
        );
    }
    let image_credential_provider = given_provider(options)?.or(kept.image_credential_provider);
    let database_volume =
        given_volume(options, kept.database_volume.as_ref())?.or(kept.database_volume);
    let registry_endpoint = match &options.registry_endpoint {
        None => None,
        Some(given) => {
            let registry = options
                .registry
                .as_ref()
                .or(kept.registry.as_ref())
                .context("--registry-endpoint says where the cluster reaches the registry: name the registry with --registry")?;
            Some(registry_endpoint(registry, given)?)
        }
    };
    Ok(Resolved {
        store,
        cluster,
        others,
        purpose,
        given,
        owner: options.owner.clone().or(kept.owner),
        repository: options
            .record
            .clone()
            .or(kept.repository)
            .unwrap_or_else(|| plan::DEFAULT_REPOSITORY.to_owned()),
        team: options
            .team
            .clone()
            .or(kept.team)
            .unwrap_or_else(|| plan::DEFAULT_TEAM.to_owned()),
        context: options.context.clone().or(kept.context),
        // Kept as a whole path, so that a run from another folder finds it.
        kubeconfig: options
            .kubeconfig
            .clone()
            .map(|path| std::path::absolute(&path).unwrap_or(path))
            .or(kept.kubeconfig),
        registry: options.registry.clone().or(kept.registry),
        registry_names,
        snapshot,
        image_credential_provider,
        database_volume,
        image_repository: given_repository
            .map(str::to_owned)
            .or(kept.image_repository)
            .unwrap_or_else(|| mirror::TENIR_REPOSITORY.to_owned()),
        registry_endpoint,
        state,
    })
}

/// Which of several onboardings a run without `--cluster` goes on with: the
/// only one that has steps left, else the cluster that a command goes to
/// when it names none. One that Tenir was taken off comes last: a run puts
/// Tenir back there.
fn goes_on(store: &Store, many: &[String]) -> anyhow::Result<String> {
    // One that cannot be read says so once it is named.
    let is = |cluster: &str, so: fn(&State) -> bool| {
        store
            .load(cluster)
            .ok()
            .flatten()
            .is_some_and(|state| so(&state))
    };
    let mut left = many
        .iter()
        .filter(|cluster| is(cluster, |s| !s.is_taken_off() && !s.is_finished()));
    if let (Some(one), None) = (left.next(), left.next()) {
        return Ok(one.clone());
    }
    let clusters = super::known::Clusters::read()?;
    let current = clusters.current().and_then(|c| c.cluster.clone());
    let default = Some(plan::DEFAULT_CLUSTER.to_owned());
    let likely: Vec<String> = [current, default]
        .into_iter()
        .flatten()
        .filter(|c| many.contains(c))
        .chain(many.iter().cloned())
        .collect();
    Ok(likely
        .iter()
        .find(|c| !is(c, State::is_taken_off))
        .or(likely.first())
        .cloned()
        .unwrap_or_else(|| plan::DEFAULT_CLUSTER.to_owned()))
}

/// A repository's name as GitHub allows it.
fn repository_name(name: &str) -> anyhow::Result<()> {
    let fits = !name.is_empty()
        && name.len() <= 100
        && name != "."
        && name != ".."
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !fits {
        bail!("{name:?} is not a repository name: letters, digits, '-', '_' and '.', at most 100");
    }
    Ok(())
}

/// A choice the flags change is undone in the state, so that its step runs
/// again with the new value, while nothing that depends on it is done.
fn revise(state: &mut State, options: &Options) -> anyhow::Result<()> {
    let changes = [
        (
            StepId::Owner,
            "--owner",
            options.owner.as_ref(),
            state.chosen.owner.clone(),
            StepId::Record,
        ),
        (
            StepId::Repository,
            "--record",
            options.record.as_ref(),
            state.chosen.repository.clone(),
            StepId::Record,
        ),
        (
            StepId::Team,
            "--team",
            options.team.as_ref(),
            state.chosen.team.clone(),
            StepId::Record,
        ),
    ];
    for (step, flag, given, kept, after) in changes {
        let (Some(given), Some(kept)) = (given, kept) else {
            continue;
        };
        let differs = if step == StepId::Owner {
            !given.eq_ignore_ascii_case(&kept)
        } else {
            *given != kept
        };
        if !differs {
            continue;
        }
        if state.is_done(after) {
            bail!(
                "{flag} {given}: onboarding of {} chose {kept}, and the step {after} that depends on it is done",
                state.cluster
            );
        }
        state.undo(step);
    }
    // What the cluster is for, and its GPUs, are in the record's charter from
    // the step record on. Until then preflight reads the cluster for them.
    if let Some(given) = options.purpose
        && given != state.chosen.purpose.unwrap_or_default()
    {
        if state.is_done(StepId::Record) {
            bail!(
                "--for: the record's charter of {} says what the cluster is for already, in mayRun, which changes in a pull request to the charter",
                state.cluster
            );
        }
        state.undo(StepId::Preflight);
        // What was read and said of its GPUs was for the other purpose.
        state.chosen.models = None;
        state.chosen.gpus = Given::default();
        // Models take their images from a mirror at most: a registry that was
        // named for tasks alone is not asked for.
        if given == Purpose::Models
            && options.mirror.is_none()
            && state.chosen.registry_names.mirror.is_none()
        {
            state.chosen.registry = None;
            state.chosen.registry_names = state::RegistryNames::default();
        }
    }
    // The cluster Tenir is installed on, and the registry the charter names,
    // change only before they are used; then down, or a new record.
    let context_given = options.context.as_ref().is_some_and(|given| {
        state
            .chosen
            .context
            .as_ref()
            .is_some_and(|kept| kept != given)
    }) || options.kubeconfig.as_ref().is_some_and(|given| {
        let given = std::path::absolute(given).unwrap_or_else(|_| given.clone());
        state
            .chosen
            .kubeconfig
            .as_ref()
            .is_some_and(|kept| *kept != given)
    });
    if context_given {
        if state.is_done(StepId::Install) {
            bail!(
                "--context {}: Tenir is installed on {} through the context {}; to install it through another, take it off first: tenir onboard down --cluster {}. Another cluster has a name of its own: tenir onboard --cluster <name> --context <context>",
                options
                    .context
                    .as_deref()
                    .or(state.chosen.context.as_deref())
                    .unwrap_or_default(),
                state.cluster,
                state.chosen.context.as_deref().unwrap_or_default(),
                state.cluster
            );
        }
        state.undo(StepId::Cluster);
        state.undo(StepId::Preflight);
        // What was read and said of the GPUs is of the cluster before. From
        // the step record on, the charter says it, and stays.
        if !state.is_done(StepId::Record) {
            state.chosen.models = None;
            state.chosen.gpus = Given::default();
        }
    }
    if Given::of(&options.gpu, &state.chosen.gpus)? != state.chosen.gpus {
        if state.is_done(StepId::Record) {
            bail!(
                "--gpu-*, --gpus-per-node, --cpu-per-gpu, --memory-per-gpu: the record's charter of {} describes its GPUs already, under gpus, which changes in a pull request to the charter",
                state.cluster
            );
        }
        state.undo(StepId::Preflight);
    }
    if let Some(given) = &options.registry
        && let Some(kept) = state.chosen.registry.clone()
        && *given != kept
    {
        if state.is_done(StepId::Record) {
            bail!(
                "--registry {given}: the record's charter of {} names the registry {kept}, which Tenir pushes wrapped images to: change it in a pull request to the charter",
                state.cluster
            );
        }
        state.undo(StepId::Preflight);
    }
    // Other settings for snapshots are judged again by preflight, until the
    // record's charter names them.
    if let Some(given) = given_storage(options)?
        && state.chosen.snapshot_storage.as_ref() != Some(&given)
    {
        if state.is_done(StepId::Record) {
            bail!(
                "--snapshot-setting: the record's charter of {} names the snapshot storage, which changes in a pull request to the charter",
                state.cluster
            );
        }
        state.undo(StepId::Preflight);
    }
    // The charter names the nodes' image credential provider from the step
    // record on. Until then preflight keeps another one.
    if let Some(given) = given_provider(options)?
        && state.chosen.image_credential_provider.as_ref() != Some(&given)
    {
        if state.is_done(StepId::Record) {
            bail!(
                "--image-credential-provider-config {}: the record's charter of {} is written already, so name the nodes' image credential provider in its imageCredentialProvider, in a pull request",
                given.config,
                state.cluster
            );
        }
        state.undo(StepId::Preflight);
    }
    // The charter names the database volume from the step record on. Until
    // then preflight judges another one again.
    if let Some(given) = given_volume(options, state.chosen.database_volume.as_ref())?
        && state.chosen.database_volume.as_ref() != Some(&given)
    {
        if state.is_done(StepId::Record) {
            bail!(
                "--database-volume-size, --database-storage-class: the record's charter of {} is written already, and Agent Substrate makes its database's volume once: name it in the charter's databaseVolume, in a pull request, before the platform's first build",
                state.cluster
            );
        }
        state.undo(StepId::Preflight);
    }
    // The mirror and the Secrets are judged again by preflight until the
    // record's charter names them.
    let given = given_names(options, &state.chosen.registry_names);
    if given != state.chosen.registry_names {
        if state.is_done(StepId::Record) {
            bail!(
                "--mirror, --push-secret, --read-secret, --pull-secret: the record's charter of {} names its registry already, which changes in a pull request to the charter",
                state.cluster
            );
        }
        state.undo(StepId::Preflight);
    }
    // The gate judges with Tenir's image from this repository, and the
    // cluster runs it: both are made again with another one, until Tenir is
    // installed.
    if let Some(given) = options.image_repository.as_deref() {
        let given = image_repository(given)?;
        let kept = state
            .chosen
            .image_repository
            .as_deref()
            .unwrap_or(mirror::TENIR_REPOSITORY);
        if given != kept {
            if state.is_done(StepId::Install) {
                bail!(
                    "--image-repository {given}: Tenir is installed on {} with its image from {kept}",
                    state.cluster
                );
            }
            state.undo(StepId::Gate);
            state.undo(StepId::Images);
        }
    }
    Ok(())
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Observed {
    github: github::Observed,
    cluster: cluster::Observed,
    registry: registry::Observed,
}

/// The three probes, run together.
async fn probe(resolved: &Resolved, api: &str) -> (Vec<Finding>, Observed) {
    let kept = |app: Option<&state::App>| app.is_some_and(state::App::kept);
    let apps_kept = resolved.state.as_ref().map_or((false, false), |s| {
        (kept(s.apps.verify.as_ref()), kept(s.apps.tenir.as_ref()))
    });
    let others_apps = state::others_apps(&resolved.store, &resolved.cluster);
    let github = github::Inputs {
        api,
        owner: resolved.owner.as_deref(),
        repository: &resolved.repository,
        cluster: &resolved.cluster,
        apps_kept,
        others_apps: &others_apps,
        made: resolved.state.as_ref().and_then(|s| s.record.as_ref()),
    };
    // Either the settings, or the bucket that a charter of 0.8.0 or 0.8.1 names.
    let storage = resolved
        .snapshot
        .clone()
        .map(SnapshotStorage::Settings)
        .or_else(|| {
            resolved
                .state
                .as_ref()
                .and_then(|s| s.chosen.snapshot.as_ref())
                .and_then(state::LegacyBucket::charter_form)
                .map(SnapshotStorage::Bucket)
        });
    // The registry and its Secrets, as the charter will name them.
    let ask = resolved.registry.as_deref().and_then(|wraps| {
        resolved
            .registry_names
            .registry(wraps)
            .ok()
            .map(|named| preflight::RegistryAsk::of(RegistryUse::Named(&named)))
    });
    let cluster = cluster::Inputs {
        context: resolved.context.as_deref(),
        kubeconfig: resolved.kubeconfig.as_deref(),
        registry: ask.as_ref(),
        storage: storage.as_ref(),
        database_volume: resolved.database_volume.as_ref(),
        purpose: resolved.purpose,
        given: &resolved.given,
        written: resolved.state.as_ref().and_then(State::written),
        name: &resolved.cluster,
        team: &resolved.team,
        again: &again(resolved),
    };
    let registry = registry::Inputs {
        named: resolved.registry.as_deref(),
        models: resolved.purpose == Some(Purpose::Models),
    };
    let ((g, github), (c, cluster), (r, registry)) = tokio::join!(
        github::probe(&github),
        cluster::probe(&cluster),
        registry::probe(&registry),
    );
    let mut findings = Vec::new();
    findings.extend(g);
    if !resolved.others.is_empty() {
        findings.push(Finding::choose(
            "cluster.onboarding",
            Probe::Cluster,
            format!(
                "The clusters onboarded on this machine: {}. This reads {}.",
                resolved.others.join(", "),
                resolved.cluster
            ),
            finding::Choice {
                flag: "--cluster",
                default: resolved.cluster.clone(),
                options: resolved.others.clone(),
            },
        ));
    }
    findings.extend(c);
    findings.extend(r);
    (
        findings,
        Observed {
            github,
            cluster,
            registry,
        },
    )
}

fn chosen(resolved: &Resolved, observed: &Observed) -> Chosen {
    Chosen {
        owner: resolved
            .owner
            .clone()
            .or_else(|| observed.github.owner.clone()),
        repository: resolved.repository.clone(),
        cluster: resolved.cluster.clone(),
        again: again(resolved),
        purpose: resolved.purpose.unwrap_or_default(),
        given: resolved.given.clone(),
        team: resolved.team.clone(),
        context: resolved
            .context
            .clone()
            .or_else(|| observed.cluster.context.clone()),
        kubeconfig: resolved.kubeconfig.clone(),
        registry: resolved.registry.clone(),
        registry_names: resolved.registry_names.clone(),
        snapshot_storage: resolved.snapshot.clone(),
        image_credential_provider: resolved.image_credential_provider.clone(),
        database_volume: resolved.database_volume.clone(),
        image_repository: resolved.image_repository.clone(),
        registry_endpoint: resolved.registry_endpoint.clone(),
    }
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Summary {
    found: usize,
    missing: usize,
    choose: usize,
    unknown: usize,
    /// The missing findings the person fixes before the steps that need them.
    blocking: usize,
}

fn summary(findings: &[Finding]) -> Summary {
    let mut summary = Summary::default();
    for f in findings {
        match f.status {
            Status::Found => summary.found += 1,
            Status::Missing => summary.missing += 1,
            Status::Choose => summary.choose += 1,
            Status::Unknown => summary.unknown += 1,
        }
        if f.blocks() {
            summary.blocking += 1;
        }
    }
    summary
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct StateFile {
    path: String,
    /// The folder beside it where the apps' keys' files go.
    keys: String,
    exists: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Report<'a> {
    cluster: &'a str,
    state: StateFile,
    summary: Summary,
    findings: &'a [Finding],
    plan: &'a Plan,
    observed: &'a Observed,
}

/// Prints through the secret filter, and without the secrets onboarding
/// holds, so that no secret is printed, even by a mistake.
fn print(text: &str) {
    print!("{}", shown::shown(text));
}

/// Exits with 0 when nothing waits on the person, and 2 when something
/// missing is theirs to fix.
async fn discover(options: &Options) -> anyhow::Result<ExitCode> {
    let resolved = resolve(options)?;
    let (findings, observed) = probe(&resolved, &options.api).await;
    let chosen = chosen(&resolved, &observed);
    let plan = plan::build(&findings, &chosen, resolved.state.as_ref());
    let path = resolved.store.path(&resolved.cluster);
    let report = Report {
        cluster: &resolved.cluster,
        state: StateFile {
            path: path.display().to_string(),
            keys: resolved.store.keys(&resolved.cluster).display().to_string(),
            exists: resolved.state.is_some(),
        },
        summary: summary(&findings),
        findings: &findings,
        plan: &plan,
        observed: &observed,
    };
    if options.json {
        print(&format!("{}\n", serde_json::to_string_pretty(&report)?));
    } else {
        print(&text(&report));
    }
    Ok(if report.summary.blocking > 0 {
        waits()
    } else {
        ExitCode::SUCCESS
    })
}

fn text(report: &Report<'_>) -> String {
    let mut out = String::new();
    for probe in [Probe::Github, Probe::Cluster, Probe::Registry] {
        let _ = writeln!(out, "{}", probe.title());
        for f in report.findings.iter().filter(|f| f.probe == probe) {
            let _ = writeln!(out, "  {:<8} {}", f.status.to_string(), f.what);
            let indent = "           ";
            match (&f.fix, f.fix_by) {
                (Some(fix), Some(FixBy::Person)) => {
                    let fix = finding::hanging(fix, indent.len() + "fix: ".len());
                    let _ = writeln!(out, "{indent}fix: {fix}");
                }
                (Some(fix), _) => {
                    let fix = finding::hanging(fix, indent.len() + "next: ".len());
                    let _ = writeln!(out, "{indent}next: {fix}");
                }
                (None, _) => {}
            }
            if let Some(choice) = &f.choice {
                let others: Vec<&str> = choice
                    .options
                    .iter()
                    .map(String::as_str)
                    .filter(|o| *o != choice.default)
                    .collect();
                // A size has no list of others.
                let or = if others.is_empty() {
                    String::new()
                } else {
                    format!("; or {}", others.join(", "))
                };
                let _ = writeln!(
                    out,
                    "{indent}{}: {} by default{or}",
                    choice.flag, choice.default
                );
            }
        }
    }
    let plan = report.plan;
    let _ = writeln!(
        out,
        "\nThe plan to {} on {}: {} steps, {} done, {} of those left are clicks on GitHub.",
        plan.chosen.goal(),
        report.cluster,
        plan.total,
        plan.done.len(),
        plan.clicks()
    );
    for step in &plan.steps {
        let mut marks = String::new();
        if !step.waits_on.is_empty() {
            let _ = write!(marks, " Waits on {}.", step.waits_on.join(", "));
        }
        if !step.built {
            marks.push_str(" Not in this release yet.");
        }
        let _ = writeln!(
            out,
            "  {:>2}. {:<6} {}{marks}",
            step.number,
            step.by.to_string(),
            step.what
        );
    }
    if !plan.done.is_empty() {
        let done: Vec<&str> = plan.done.iter().map(|s| s.name()).collect();
        let _ = writeln!(out, "  Done: {}.", done.join(", "));
    }
    if let Some(next) = plan.next() {
        let _ = writeln!(out, "Next: step {}, {}.", next.number, next.id);
    }
    let blocking: Vec<&Finding> = report.findings.iter().filter(|f| f.blocks()).collect();
    if !blocking.is_empty() {
        let _ = writeln!(out, "\nFix first:");
        for f in blocking {
            let fix = finding::hanging(f.fix.as_deref().unwrap_or(""), f.id.len() + 4);
            let _ = writeln!(out, "  {}: {fix}", f.id);
        }
    }
    let _ = writeln!(
        out,
        "\nState: {}{}.",
        report.state.path,
        if report.state.exists {
            ""
        } else {
            ", not written yet"
        }
    );
    let _ = writeln!(
        out,
        "tenir onboard runs these steps in order, and stops at the first that this release cannot run yet."
    );
    out
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Stopped {
    step: StepId,
    number: usize,
    by: By,
    what: String,
    /// `not-built`, `failed`, or `waits` for the person.
    reason: &'static str,
    why: String,
    /// The command that goes on, where it is not the same again.
    #[serde(skip_serializing_if = "Option::is_none")]
    run: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    fixes: Vec<Finding>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Ran {
    cluster: String,
    state: StateFile,
    /// The steps this run did.
    done: Vec<StepId>,
    /// Where it stopped; absent once every step is done.
    #[serde(skip_serializing_if = "Option::is_none")]
    stopped: Option<Stopped>,
    total: usize,
    /// The command that comes next, once every step is done on a cluster for
    /// models: it declares a first one.
    #[serde(skip_serializing_if = "Option::is_none")]
    next: Option<String>,
}

/// Asks what a cluster with GPU nodes is for, once: a script is never asked,
/// and gets what it had before, tasks. An empty answer is tasks too.
fn ask_purpose(ask: &mut dyn FnMut(&str) -> anyhow::Result<String>) -> anyhow::Result<Purpose> {
    loop {
        match ask("This cluster has GPU nodes. What is it for, tasks or models? [tasks]")?.trim() {
            "" | "tasks" => return Ok(Purpose::Tasks),
            "models" => return Ok(Purpose::Models),
            _ => {}
        }
    }
}

/// Runs the plan from where the state stopped. Exits with 0 once every
/// step is done, 2 when a step waits on the person, and 1 when one cannot
/// run in this release or fails.
async fn go(options: &Options) -> anyhow::Result<ExitCode> {
    let mut options = options.clone();
    let mut resolved = resolve(&options)?;
    for_models::open(resolved.purpose.unwrap_or_default())?;
    if !resolved.others.is_empty() && resolved.state.as_ref().is_some_and(State::is_taken_off) {
        // Where Tenir goes back is named, never picked.
        bail!(
            "nothing was changed: Tenir was taken off {0}, and a run puts it back. Name the cluster that you mean: tenir onboard --cluster {0}",
            resolved.cluster
        );
    }
    let (mut findings, mut observed) = probe(&resolved, &options.api).await;
    let interactive = !options.json && std::io::IsTerminal::is_terminal(&std::io::stdin());
    // Nobody reads a question that goes to a file, and `--yes` asks none.
    let asks = interactive && !options.yes && std::io::IsTerminal::is_terminal(&std::io::stdout());
    if asks && resolved.purpose.is_none() && observed.cluster.gpu_nodes > 0 {
        // The answer is taken as the flag is, so what was done and chosen for
        // the other purpose goes in the same way.
        options.purpose = Some(ask_purpose(&mut run::ask_text)?);
        resolved = resolve(&options)?;
        if options.purpose == Some(Purpose::Models) {
            (findings, observed) = probe(&resolved, &options.api).await;
        }
    }
    let options = &options;
    let chosen = chosen(&resolved, &observed);
    let plan = plan::build(&findings, &chosen, resolved.state.as_ref());
    let mut state = resolved
        .state
        .clone()
        .unwrap_or_else(|| State::new(&resolved.cluster));
    let purpose = options
        .purpose
        .or(resolved.purpose)
        .filter(|_| !state.is_done(StepId::Record))
        .or(state.chosen.purpose);
    if purpose != state.chosen.purpose {
        state.chosen.purpose = purpose;
        // Kept at once, with what it undid: this run may wait before a step
        // ends, also the first, and the next one goes on without the flag.
        if resolved.state.is_some() || options.purpose.is_some() {
            resolved.store.save(&state)?;
        }
    }
    let mut out = String::new();
    if !options.json {
        let _ = writeln!(
            out,
            "tenir onboard: the cluster {}, the record {}; {} of {} steps done.",
            resolved.cluster,
            chosen.record(),
            plan.done.len(),
            plan.total
        );
        print(&out);
        out.clear();
    }
    let mut done = Vec::new();
    let json = options.json;
    let say = |line: &str| {
        if !json {
            print(&format!("       {line}\n"));
        }
    };
    // What the person must do is told even in JSON, on the standard error.
    let tell = |line: &str| {
        let line = shown::shown(line);
        if json {
            eprintln!("{line}");
        } else {
            println!("       {line}");
        }
    };
    let env = run::Env {
        yes: options.yes,
        approve: options.approve.clone(),
        again: plan.chosen.again.clone(),
        interactive,
        asks,
        store: &resolved.store,
        api: options.api.clone(),
        web: options.github.clone(),
        sample_endpoints: options.sample_endpoint.clone(),
        tell: &tell,
        say: &say,
    };
    let until = match &options.stop_after {
        Some(name) => Some(
            StepId::ALL
                .into_iter()
                .find(|id| id.name() == name)
                .ok_or_else(|| anyhow::anyhow!("--stop-after {name}: no step has that name"))?,
        ),
        None => None,
    };
    let end = run::run_until(
        &plan,
        &resolved.store,
        &mut state,
        &mut run::Release {
            plan: &plan,
            env: &env,
            listener: None,
            named: Default::default(),
        },
        &mut |step| {
            done.push(step.id);
            if !json {
                print(&format!("  {:>2}. done   {}\n", step.number, step.what));
            }
        },
        until,
    )
    .await?;
    let stopped = match end {
        run::End::Kept | run::End::Until(_) => None,
        run::End::NotBuilt(step) => Some(Stopped {
            step: step.id,
            number: step.number,
            by: step.by,
            what: step.what.clone(),
            reason: "not-built",
            why: "this release of tenir cannot run this step yet".to_owned(),
            run: None,
            fixes: Vec::new(),
        }),
        run::End::Waits { step, why, run } => Some(Stopped {
            step: step.id,
            number: step.number,
            by: step.by,
            what: step.what.clone(),
            reason: "waits",
            why,
            run,
            fixes: findings
                .iter()
                .filter(|f| step.waits_on.contains(&f.id))
                .cloned()
                .collect(),
        }),
        run::End::Failed { step, why } => {
            // The error is told as any other is, and the run then says
            // where it stopped.
            tell_error(&why);
            Some(Stopped {
                step: step.id,
                number: step.number,
                by: step.by,
                what: step.what.clone(),
                reason: "failed",
                why: shown::shown(&why),
                run: None,
                fixes: Vec::new(),
            })
        }
    };
    let path = resolved.store.path(&resolved.cluster);
    let ran = Ran {
        cluster: resolved.cluster.clone(),
        state: StateFile {
            path: path.display().to_string(),
            keys: resolved.store.keys(&resolved.cluster).display().to_string(),
            exists: path.is_file(),
        },
        done,
        next: (stopped.is_none() && until.is_none())
            .then(|| state.declare_a_model())
            .flatten(),
        stopped,
        total: plan.total,
    };
    if json {
        print(&format!("{}\n", serde_json::to_string_pretty(&ran)?));
    } else {
        let again = again(&resolved);
        match &ran.stopped {
            None if until.is_some() => {
                let _ = writeln!(
                    out,
                    "Done up to the step {}, as asked. {again} goes on from there.",
                    options.stop_after.as_deref().unwrap_or_default()
                );
            }
            None => {
                let _ = writeln!(out, "Every step is done.");
                if let Some(models) = state.models() {
                    let flag = super::known::flag_for(Some(&resolved.cluster));
                    let preflight = preflight_by_the_record(&state);
                    out.push_str(&models.end(&resolved.cluster, &resolved.team, &flag, &preflight));
                }
                if let Some(beside) = super::known::beside(&resolved.cluster)? {
                    for line in beside.lines() {
                        let _ = writeln!(out, "{line}");
                    }
                }
            }
            Some(stopped) => {
                let _ = writeln!(
                    out,
                    "Step {} of {}, {} (by {}): {}",
                    stopped.number, ran.total, stopped.step, stopped.by, stopped.what
                );
                if stopped.reason == "not-built" {
                    let _ = writeln!(
                        out,
                        "  This release of tenir cannot run this step yet, so the run stops here, having changed nothing for it."
                    );
                } else if stopped.reason == "failed" {
                    let _ = writeln!(
                        out,
                        "  It failed, with the error above. Once that is fixed, run {again} again."
                    );
                } else if let Some(run) = &stopped.run {
                    let why = finding::hanging(&stopped.why, 2);
                    let _ = writeln!(out, "  It waits on you: {why}\n  {run}");
                } else {
                    let _ = writeln!(out, "  It waits on you: {}.", stopped.why);
                    for f in &stopped.fixes {
                        let _ = writeln!(out, "  {}: {}", f.id, f.what);
                        if let Some(fix) = &f.fix {
                            let fix = finding::hanging(fix, "    fix: ".len());
                            let _ = writeln!(out, "    fix: {fix}");
                        }
                    }
                    let _ = writeln!(out, "  Then run {again} again.");
                }
                let goes_on = match stopped.run {
                    Some(_) => String::new(),
                    None => format!("; {again} goes on from there"),
                };
                let _ = writeln!(
                    out,
                    "The steps done are kept in {}{goes_on}.",
                    ran.state.path
                );
            }
        }
        print(&out);
    }
    Ok(ExitCode::from(status(ran.stopped.as_ref())))
}

/// The command that judges the cluster by the charter in its record, which is
/// on GitHub.
fn preflight_by_the_record(state: &State) -> String {
    let record = state.record.as_ref().map(|r| r.repository.as_str());
    let record = record.unwrap_or("<owner>/<record>");
    let chosen = &state.chosen;
    let kubeconfig = chosen.kubeconfig.as_ref().map(|p| p.display().to_string());
    let preflight = cluster::preflight_command(
        chosen.context.as_deref().unwrap_or_default(),
        kubeconfig.as_deref(),
    );
    for_models::with_the_charter(record, &state.cluster, &preflight)
}

/// A run's exit status: 0 when done, 2 when it waits on the person, and 1
/// when it stops otherwise, such as at a step this release cannot run.
fn status(stopped: Option<&Stopped>) -> u8 {
    match stopped {
        None => 0,
        Some(stopped) if stopped.reason == "waits" => 2,
        Some(_) => 1,
    }
}

/// The registry's Secrets that the state names, which are in Tenir's
/// namespace; `None` when no registry is chosen.
fn registry_secrets(state: &State) -> Option<Vec<String>> {
    let wraps = state.chosen.registry.as_deref()?;
    let registry = state.chosen.registry_names.registry(wraps).ok()?;
    Some(
        RegistryUse::Named(&registry)
            .named_secrets()
            .into_iter()
            .map(str::to_owned)
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An empty answer is tasks, and one that is neither is asked again.
    #[test]
    fn what_a_cluster_is_for_is_asked_until_it_is_said() {
        for (answers, purpose, asked) in [
            (&[""][..], Purpose::Tasks, 1),
            (&["tasks"], Purpose::Tasks, 1),
            (&["model", "yes", " models "], Purpose::Models, 3),
        ] {
            let mut left = answers.iter();
            let mut count = 0;
            let said = ask_purpose(&mut |_| {
                count += 1;
                Ok((*left.next().context("asked too often")?).to_owned())
            });
            assert_eq!((said.expect("an answer"), count), (purpose, asked));
        }
        assert!(ask_purpose(&mut |_| bail!("no answer was given")).is_err());
    }

    fn stopped(reason: &'static str) -> Stopped {
        Stopped {
            step: StepId::Install,
            number: 15,
            by: By::Tenir,
            what: "Install Tenir".to_owned(),
            reason,
            why: String::new(),
            run: None,
            fixes: Vec::new(),
        }
    }

    #[test]
    fn a_run_exits_with_0_when_done_2_when_it_waits_and_1_otherwise() {
        assert_eq!(status(None), 0);
        assert_eq!(status(Some(&stopped("waits"))), 2);
        assert_eq!(status(Some(&stopped("not-built"))), 1);
    }

    #[test]
    fn the_registry_endpoint_is_for_the_registry_s_host() {
        let registry = "localhost:5021/tenir";
        let plain = registry_endpoint(registry, "http://tenir-any-registry:5000").expect("plain");
        assert_eq!(
            plain.to_string(),
            "localhost:5021=http://tenir-any-registry:5000"
        );
        let bare = registry_endpoint(registry, "registry.internal:443").expect("bare");
        assert_eq!(
            bare.to_string(),
            "localhost:5021=https://registry.internal:443"
        );
        for wrong in ["ftp://x:1", "http://", "http://x:1/path"] {
            assert!(registry_endpoint(registry, wrong).is_err(), "{wrong}");
        }
    }
}
