// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir init`: the starting files of a record repository. It never
//! overwrites a file, so running it again changes nothing.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, bail};
use serde::Deserialize;
use tenir_cluster::collect;
use tenir_record::Name;
use tenir_record::charter::{DatabaseVolume, ImageCredentialProvider, SnapshotSettings};
use tenir_record::values::{Login, NodePath, Quantity, RegistryPath, StorageClassName};

use super::for_models::{self, Given, GpuArgs, Purpose, Settled};

#[derive(Debug, clap::Args)]
pub struct Init {
    /// The folder to write the record into: a clone of its repository.
    #[arg(long, value_name = "FOLDER", default_value = ".", alias = "repo")]
    pub dir: PathBuf,
    /// The cluster the charter is for.
    #[arg(long)]
    pub cluster: String,
    /// The login of someone in the ops crew. Repeat it for each.
    #[arg(long = "ops", value_name = "LOGIN", required = true)]
    pub ops: Vec<String>,
    /// The login that Tenir's pull requests come from.
    #[arg(long, default_value = "tenir[bot]")]
    pub bot: String,
    /// A report of `tenir preflight --json`, to fill in what the charter must reuse.
    #[arg(long, value_name = "FILE")]
    pub from_preflight: Option<PathBuf>,
}

/// `tenir init`'s flags: [`Init`]'s, which onboarding fills too, the
/// snapshot bucket, the nodes' image credential provider and the volume of
/// Agent Substrate's database.
#[derive(Debug, clap::Args)]
pub struct InitCommand {
    #[command(flatten)]
    pub init: Init,
    /// What the cluster is for. For `models`, the charter lets teams serve
    /// models on its GPUs, and holds nothing of tasks.
    #[arg(long = "for", value_enum, value_name = "WHAT", default_value_t = Purpose::Tasks)]
    pub purpose: Purpose,
    #[command(flatten)]
    pub gpu: GpuArgs,
    #[command(flatten)]
    pub snapshot_storage: super::snapshot_storage::SnapshotStorageArgs,
    #[command(flatten)]
    pub image_credential_provider: ImageCredentialProviderArgs,
    #[command(flatten)]
    pub database_volume: DatabaseVolumeArgs,
}

/// The volume of Agent Substrate's database, for the charter's
/// `databaseVolume`.
#[derive(Debug, Default, clap::Args)]
pub struct DatabaseVolumeArgs {
    /// The size of Agent Substrate's database volume, such as 100Gi, for
    /// the charter's databaseVolume. A cloud's disk quota must allow it.
    /// Without it, 500Gi.
    #[arg(long, value_name = "SIZE")]
    pub database_volume_size: Option<String>,
    /// The StorageClass that Agent Substrate's database volume is made
    /// from, for the charter's databaseVolume. Without it, the cluster's
    /// default.
    #[arg(long, value_name = "CLASS")]
    pub database_storage_class: Option<String>,
}

/// The database volume that the two flags name, checked as the charter
/// checks it; none without either.
pub fn database_volume(
    size: Option<&str>,
    storage_class: Option<&str>,
) -> anyhow::Result<Option<DatabaseVolume>> {
    if size.is_none() && storage_class.is_none() {
        return Ok(None);
    }
    let size = match size {
        Some(size) => {
            let size = Quantity::parse(size)
                .map_err(anyhow::Error::msg)
                .context("--database-volume-size")?;
            if let Some(problem) = DatabaseVolume::size_problem(&size) {
                bail!("--database-volume-size: {problem}");
            }
            Some(size)
        }
        None => None,
    };
    let storage_class = match storage_class {
        Some(class) => Some(
            StorageClassName::parse(class)
                .map_err(anyhow::Error::msg)
                .context("--database-storage-class")?,
        ),
        None => None,
    };
    Ok(Some(DatabaseVolume {
        size,
        storage_class,
    }))
}

/// The nodes' image credential provider, for the charter's
/// `imageCredentialProvider`: both paths, or neither.
#[derive(Debug, Default, clap::Args)]
pub struct ImageCredentialProviderArgs {
    /// The config file of the image credential provider on the nodes, for
    /// the charter's imageCredentialProvider. Needed when the nodes must
    /// sign in to your registry to pull from it.
    #[arg(
        long,
        value_name = "PATH",
        requires = "image_credential_provider_bin_dir"
    )]
    pub image_credential_provider_config: Option<String>,
    /// The folder of the image credential provider's plugins on the nodes.
    #[arg(
        long,
        value_name = "PATH",
        requires = "image_credential_provider_config"
    )]
    pub image_credential_provider_bin_dir: Option<String>,
}

/// The image credential provider that the two flags name, checked as the
/// charter checks it; none without them.
pub fn image_credential_provider(
    config: Option<&str>,
    bin_dir: Option<&str>,
) -> anyhow::Result<Option<ImageCredentialProvider>> {
    let (Some(config), Some(bin_dir)) = (config, bin_dir) else {
        return Ok(None);
    };
    Ok(Some(ImageCredentialProvider {
        config: NodePath::parse(config)
            .map_err(anyhow::Error::msg)
            .context("--image-credential-provider-config")?,
        bin_dir: NodePath::parse(bin_dir)
            .map_err(anyhow::Error::msg)
            .context("--image-credential-provider-bin-dir")?,
    }))
}

const CHARTER: &str = include_str!("../../assets/init/charter.yaml");
const WORKFLOW: &str = include_str!("../../assets/init/tenir-verify.yml");
const CODEOWNERS: &str = include_str!("../../assets/init/CODEOWNERS");
const README: &str = include_str!("../../assets/init/README.md");

/// The commented line of the charter template that the `--snapshot-*`
/// flags replace.
const STORAGE_LINE: &str = "# snapshotStorage: { settings: { storage.snapshotLocation: \"s3://acme-snapshots/\" }, plugin: { ATE_STORAGE_BACKEND: s3 }, secret: acme-snapshot-keys }\n";

/// The commented line of the charter template that the two flags of the
/// image credential provider replace.
const PROVIDER_LINE: &str = "# imageCredentialProvider: { config: /etc/kubelet/credential-providers.yaml, binDir: /usr/libexec/kubelet-plugins }\n";

/// The commented line of the charter template that the two flags of the
/// database volume replace.
const VOLUME_LINE: &str = "# databaseVolume: { size: 100Gi, storageClass: standard-rwo }\n";

/// The last class of the charter template that every release knows, and the
/// two of models after it.
pub const LAST_CLASS: &str = "  team: ask\n";
pub const MODEL_CLASSES: &str = "  model-climb: alone\n  model-expose: ask\n";

/// The charter template, with the two classes of models where this build
/// serves them. A release before those classes cannot read a charter that
/// names them, so a charter gets them only once they do something.
fn charter_template(models: bool) -> String {
    if models {
        CHARTER.replacen(LAST_CLASS, &format!("{LAST_CLASS}{MODEL_CLASSES}"), 1)
    } else {
        CHARTER.to_owned()
    }
}

/// Files by their paths in the record.
type Files = Vec<(String, String)>;

/// The files `init` writes, by path, filled in for these arguments, the
/// charter's snapshot bucket, the nodes' image credential provider and the
/// database volume. Then what a person is told of the GPUs that a report shows.
fn files_for(command: &InitCommand) -> anyhow::Result<(Files, Vec<String>)> {
    let storage = command.snapshot_storage.storage()?;
    let provider = &command.image_credential_provider;
    let provider = image_credential_provider(
        provider.image_credential_provider_config.as_deref(),
        provider.image_credential_provider_bin_dir.as_deref(),
    )?;
    let volume = database_volume(
        command.database_volume.database_volume_size.as_deref(),
        command.database_volume.database_storage_class.as_deref(),
    )?;
    let mut files = files_from(&command.init)?;
    let (_, charter) = &mut files[0];
    if command.purpose == Purpose::Models {
        if storage.is_some() || provider.is_some() || volume.is_some() {
            bail!("{}", for_models::OF_TASKS);
        }
        let given = Given::of(&command.gpu, &Given::default())?;
        let models = models_of(command.init.from_preflight.as_deref(), &given)?;
        *charter = for_models::charter(charter, models.as_ref(), None)?;
        let read = models.filter(|_| command.init.from_preflight.is_some());
        return Ok((files, read.map(|m| m.types()).unwrap_or_default()));
    }
    if command.gpu != GpuArgs::default() {
        bail!("{}", for_models::OF_MODELS);
    }
    *charter = charter_with_storage(charter, storage.as_ref())?;
    *charter = charter_with_provider(charter, provider.as_ref())?;
    *charter = charter_with_database_volume(charter, volume.as_ref())?;
    Ok((files, Vec::new()))
}

/// What a charter for models says of the cluster: from the flags, or from the
/// nodes in the report of `tenir preflight --json`. `None` where neither
/// says, and the charter then holds an example.
fn models_of(report: Option<&Path>, given: &Given) -> anyhow::Result<Option<for_models::Models>> {
    #[derive(Deserialize)]
    struct Report {
        observed: Seen,
    }
    #[derive(Deserialize)]
    struct Seen {
        collection: collect::Collection,
    }
    let seen = match report {
        Some(file) => {
            let text = std::fs::read_to_string(file)
                .with_context(|| format!("reading {}", file.display()))?;
            let report: Report = serde_json::from_str(&text).with_context(|| {
                format!(
                    "{} is not a report of tenir preflight --json",
                    file.display()
                )
            })?;
            Some(report.observed.collection)
        }
        None => None,
    };
    match (&seen, &given.described) {
        (Some(seen), _) => match for_models::settle(seen, given).map_err(anyhow::Error::msg)? {
            Settled::Ready(models) => Ok(Some(models)),
            Settled::NoNode => Ok(None),
            other => match other.waits("tenir init", "kubectl") {
                Some(wait) => bail!("{wait}"),
                None => Ok(None),
            },
        },
        (None, Some(gpu)) => Ok(Some(for_models::Models::described(gpu))),
        (None, None) if given.is_empty() => Ok(None),
        (None, None) => bail!(
            "--gpu-memory: it goes with --gpu-nodes, or with --from-preflight for nodes that do not report it"
        ),
    }
}

/// The charter `init` writes, with its `databaseVolume` line for `volume`,
/// or as it is without one.
pub fn charter_with_database_volume(
    charter: &str,
    volume: Option<&DatabaseVolume>,
) -> anyhow::Result<String> {
    let Some(volume) = volume else {
        return Ok(charter.to_owned());
    };
    if !charter.contains(VOLUME_LINE) {
        bail!("the charter template no longer has the line --database-volume-size fills");
    }
    let mut fields = Vec::new();
    if let Some(size) = &volume.size {
        fields.push(format!("size: \"{size}\""));
    }
    if let Some(class) = &volume.storage_class {
        fields.push(format!("storageClass: \"{class}\""));
    }
    let line = format!("databaseVolume: {{ {} }}\n", fields.join(", "));
    Ok(charter.replacen(VOLUME_LINE, &line, 1))
}

/// The charter `init` writes, with its `imageCredentialProvider` line for
/// `provider`, or as it is without one.
pub fn charter_with_provider(
    charter: &str,
    provider: Option<&ImageCredentialProvider>,
) -> anyhow::Result<String> {
    let Some(provider) = provider else {
        return Ok(charter.to_owned());
    };
    if !charter.contains(PROVIDER_LINE) {
        bail!(
            "the charter template no longer has the line --image-credential-provider-config fills"
        );
    }
    let line = format!(
        "imageCredentialProvider: {{ config: \"{}\", binDir: \"{}\" }}\n",
        provider.config, provider.bin_dir
    );
    Ok(charter.replacen(PROVIDER_LINE, &line, 1))
}

/// The charter `init` writes, with its `snapshotStorage` for `storage`, or
/// as it is without one.
pub fn charter_with_storage(
    charter: &str,
    storage: Option<&SnapshotSettings>,
) -> anyhow::Result<String> {
    let Some(storage) = storage else {
        return Ok(charter.to_owned());
    };
    if !charter.contains(STORAGE_LINE) {
        bail!("the charter template no longer has the line --snapshot-setting fills");
    }
    Ok(charter.replacen(
        STORAGE_LINE,
        &super::snapshot_storage::charter_lines(storage),
        1,
    ))
}

fn files_from(args: &Init) -> anyhow::Result<Vec<(String, String)>> {
    let report = match &args.from_preflight {
        Some(file) => Some((
            std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?,
            file.display().to_string(),
        )),
        None => None,
    };
    files_with_report(
        args,
        report
            .as_ref()
            .map(|(text, name)| (text.as_str(), name.as_str())),
    )
}

/// The files `init` writes, with a report of `tenir preflight --json` given
/// as text, and the name it is known by, in place of `--from-preflight`.
pub fn files_with_report(
    args: &Init,
    report: Option<(&str, &str)>,
) -> anyhow::Result<Vec<(String, String)>> {
    let cluster = Name::new(&args.cluster).context("--cluster")?;
    let mut ops = Vec::new();
    for login in &args.ops {
        let login = Login::parse(login)
            .map_err(anyhow::Error::msg)
            .context("--ops")?;
        if login.is_bot() {
            bail!("--ops: {login} is a bot, and a bot cannot be ops");
        }
        ops.push(login);
    }
    let bot = Login::parse(&args.bot)
        .map_err(anyhow::Error::msg)
        .context("--bot")?;
    let fill = |text: &str| {
        text.replace("__CLUSTER__", cluster.as_str())
            .replace("__BOT__", bot.as_str())
            .replace(
                "__OPS__",
                &ops.iter().map(Login::as_str).collect::<Vec<_>>().join(", "),
            )
            .replace(
                "__OPS_HANDLES__",
                &ops.iter()
                    .map(|l| format!("@{l}"))
                    .collect::<Vec<_>>()
                    .join(" "),
            )
            .replace("__TENIR_VERSION__", env!("CARGO_PKG_VERSION"))
    };
    let template = fill(&charter_template(tenir_charter::models::SERVED));
    let charter = match report {
        Some((text, name)) => from_preflight(&template, text, name)?,
        None => template,
    };
    Ok(vec![
        (format!("charter/{cluster}.yaml"), charter),
        (
            ".github/workflows/tenir-verify.yml".to_owned(),
            fill(WORKFLOW),
        ),
        ("CODEOWNERS".to_owned(), fill(CODEOWNERS)),
        ("README.md".to_owned(), fill(README)),
    ])
}

pub fn run(command: &InitCommand) -> anyhow::Result<ExitCode> {
    for_models::open(command.purpose)?;
    let args = &command.init;
    let (files, told) = files_for(command)?;
    for (path, content) in files {
        let target = args.dir.join(&path);
        if exists(&target)? {
            println!("kept    {path}");
            continue;
        }
        if let Some(dir) = target.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        std::fs::write(&target, content)
            .with_context(|| format!("writing {}", target.display()))?;
        println!("wrote   {path}");
    }
    for line in told {
        println!("{line}");
    }
    Ok(ExitCode::SUCCESS)
}

/// The parts of a preflight report that the charter draft uses.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Preflight {
    summary: Summary,
    findings: Vec<Finding>,
    gitops: GitOps,
    platform: Vec<Component>,
    observed: Observed,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Summary {
    met: usize,
    not_met: usize,
    unknown: usize,
}

#[derive(Debug, Deserialize)]
struct Finding {
    pack: String,
    id: String,
    status: String,
}

#[derive(Debug, Deserialize)]
struct GitOps {
    engine: String,
}

#[derive(Debug, Deserialize)]
struct Component {
    name: String,
    namespace: String,
    version: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Observed {
    collection: Collection,
    registry: Option<Registry>,
}

#[derive(Debug, Deserialize)]
struct Collection {
    server: Fact<Server>,
    nodes: Fact<Vec<Node>>,
}

#[derive(Debug, Deserialize)]
struct Fact<T> {
    at: String,
    value: Option<T>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Server {
    git_version: String,
}

#[derive(Debug, Deserialize)]
struct Node {
    architecture: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Registry {
    wraps: String,
    mirror: Option<String>,
    push_secret: Option<String>,
    read_secret: Option<String>,
    pull_secret: Option<String>,
}

const REUSE_BLOCK: &str =
    "# What Tenir must reuse, for example { gitops: argo-cd }.\nmustReuse: {}\n";
const REGISTRY_EXAMPLE: &str = "# The registry Tenir pushes wrapped images to, and the Secrets you make for it\n# in tenir-system, for example:\n# registry: { wraps: registry.example.com/acme/agents, pushSecret: tenir-registry-push }\n";
const FIRST_FIELD: &str = "kind: Charter\n";

/// The charter draft with what preflight found: what must be reused, and a
/// note of what it saw above the fields.
fn from_preflight(charter: &str, text: &str, name: &str) -> anyhow::Result<String> {
    let report: Preflight = serde_json::from_str(text)
        .with_context(|| format!("{name} is not a report of tenir preflight --json"))?;
    if !charter.contains(REUSE_BLOCK) || !charter.contains(FIRST_FIELD) {
        bail!("the charter template no longer has the parts the preflight draft fills");
    }

    let mut reuse = Vec::new();
    let mut reuse_note = "# What Tenir must reuse, from preflight.".to_owned();
    match report.gitops.engine.as_str() {
        "argo-cd" | "argo-cd-and-flux" => reuse.push("gitops: argo-cd".to_owned()),
        "flux" => {
            reuse_note.push_str(
                "\n# Flux is there, and Tenir drives Argo CD only for now: install Argo CD next\n\
                 # to it and add gitops: argo-cd, or wait for a Flux adapter.",
            );
        }
        _ => reuse_note.push_str(" No GitOps engine is there, so Tenir installs Argo CD."),
    }
    let reuse_line = format!("mustReuse: {{ {} }}", reuse.join(", "));
    let mut registry_block = None;
    let reuse_line = if reuse.is_empty() {
        "mustReuse: {}".to_owned()
    } else {
        reuse_line
    };
    if let Some(registry) = &report.observed.registry {
        let path = RegistryPath::parse(&registry.wraps)
            .map_err(anyhow::Error::msg)
            .context("the registry in the preflight report")?;
        let mut fields = vec![
            format!("wraps: {path}"),
            format!(
                "pushSecret: {}",
                registry
                    .push_secret
                    .as_deref()
                    .unwrap_or(super::registry_secrets::DEFAULT_PUSH_SECRET)
            ),
        ];
        if let Some(mirror) = &registry.mirror {
            let mirror = RegistryPath::parse(mirror)
                .map_err(anyhow::Error::msg)
                .context("the mirror in the preflight report")?;
            fields.insert(1, format!("mirror: {mirror}"));
        }
        fields.extend(
            registry
                .read_secret
                .as_ref()
                .map(|s| format!("readSecret: {s}")),
        );
        fields.extend(
            registry
                .pull_secret
                .as_ref()
                .map(|s| format!("pullSecret: {s}")),
        );
        registry_block = Some(format!(
            "# The registry Tenir pushes wrapped images to, from preflight, and the Secrets\n# you make for it in {}.\nregistry: {{ {} }}\n",
            super::registry_secrets::namespace(),
            fields.join(", ")
        ));
    }

    let mut seen = vec![preflight_line(&report)];
    let open: Vec<String> = report
        .findings
        .iter()
        .filter(|f| f.status != "met")
        .map(|f| format!("{}/{} ({})", f.pack, f.id, f.status.replace('-', " ")))
        .collect();
    let s = &report.summary;
    let mut counts = format!(
        "{} requirements met, {} not met, {} unknown",
        s.met, s.not_met, s.unknown
    );
    if !open.is_empty() {
        counts.push_str(&format!(": {}", open.join(", ")));
    }
    seen.push(format!("{counts}."));
    seen.push(match report.platform.is_empty() {
        true => "Nothing of the platform is there yet.".to_owned(),
        false => format!(
            "Already there: {}.",
            report
                .platform
                .iter()
                .map(|c| {
                    let version = c
                        .version
                        .as_deref()
                        .map(|v| format!(" {}", super::short_version(v)))
                        .unwrap_or_default();
                    format!("{}{version} in {}", c.name, c.namespace)
                })
                .collect::<Vec<_>>()
                .join(", ")
        ),
    });
    let note: String = seen.iter().map(|line| format!("# {line}\n")).collect();

    let charter = charter
        .replacen(FIRST_FIELD, &format!("{note}{FIRST_FIELD}"), 1)
        .replacen(REUSE_BLOCK, &format!("{reuse_note}\n{reuse_line}\n"), 1);
    Ok(match registry_block {
        Some(block) => charter.replacen(REGISTRY_EXAMPLE, &block, 1),
        None => charter,
    })
}

fn preflight_line(report: &Preflight) -> String {
    let collection = &report.observed.collection;
    let server = collection
        .server
        .value
        .as_ref()
        .map_or("an unknown Kubernetes", |s| s.git_version.as_str());
    let nodes = match &collection.nodes.value {
        None => "nodes that could not be read".to_owned(),
        Some(nodes) => {
            let mut architectures: Vec<&str> =
                nodes.iter().map(|n| n.architecture.as_str()).collect();
            architectures.sort_unstable();
            architectures.dedup();
            let count = if nodes.len() == 1 {
                "1 node".to_owned()
            } else {
                format!("{} nodes", nodes.len())
            };
            format!("{count}, {}", architectures.join(" and "))
        }
    };
    format!(
        "Drafted from tenir preflight at {}: Kubernetes {server} on {nodes}.",
        collection.server.at
    )
}

/// Whether anything, a link included, is at `path`.
fn exists(path: &Path) -> anyhow::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("looking at {}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use tenir_record::charter::{Authority, AuthorityClass, Charter};

    use super::*;

    /// 0.9.0 cannot read a charter with a class it does not know.
    #[test]
    fn a_charter_names_the_classes_of_models_only_where_models_are_served() {
        let classes = |models: bool| {
            let text = charter_template(models)
                .replace("__CLUSTER__", "lab")
                .replace("__BOT__", "tenir[bot]")
                .replace("__OPS__", "avery");
            let charter: Charter = serde_saphyr::from_str(&text).expect("a charter");
            [AuthorityClass::ModelClimb, AuthorityClass::ModelExpose]
                .map(|class| charter.authority.get(&class).copied())
        };
        assert_eq!(classes(false), [None, None]);
        assert_eq!(
            classes(true),
            [Some(Authority::Alone), Some(Authority::Ask)]
        );
        let written = CHARTER.contains("model-climb");
        assert!(!written, "the template of every build names neither");
    }
}
