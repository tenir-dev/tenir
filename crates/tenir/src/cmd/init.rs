// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir init`: the starting files of a record repository. It never
//! overwrites a file, so running it again changes nothing.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, bail};
use serde::Deserialize;
use tenir_record::Name;
use tenir_record::values::{BucketName, Login, RegistryPath, StorageEndpoint, StorageRegion};

#[derive(Debug, clap::Args)]
pub struct Init {
    /// The record repository to write into.
    #[arg(long, default_value = ".")]
    pub repo: PathBuf,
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

/// `tenir init`'s flags: [`Init`]'s, which onboarding fills too, and the
/// snapshot bucket.
#[derive(Debug, clap::Args)]
pub struct InitCommand {
    #[command(flatten)]
    pub init: Init,
    #[command(flatten)]
    pub snapshot_storage: SnapshotStorageArgs,
}

/// The S3-compatible bucket where Agent Substrate keeps sandbox snapshots,
/// for the charter's `snapshotStorage`. Its keys never go in the record.
#[derive(Debug, Default, clap::Args)]
pub struct SnapshotStorageArgs {
    /// The S3-compatible object store's endpoint, its https:// or http://
    /// address, for the charter's snapshotStorage.
    #[arg(long, value_name = "URL", requires = "snapshot_bucket")]
    pub snapshot_endpoint: Option<String>,
    /// The bucket where Agent Substrate keeps sandbox snapshots.
    #[arg(long, value_name = "BUCKET", requires = "snapshot_endpoint")]
    pub snapshot_bucket: Option<String>,
    /// The object store's region. Without it, us-east-1.
    #[arg(long, value_name = "REGION", requires = "snapshot_endpoint")]
    pub snapshot_region: Option<String>,
}

const CHARTER: &str = include_str!("../../assets/init/charter.yaml");
const WORKFLOW: &str = include_str!("../../assets/init/tenir-verify.yml");
const CODEOWNERS: &str = include_str!("../../assets/init/CODEOWNERS");
const README: &str = include_str!("../../assets/init/README.md");

/// The commented line of the charter template that `--snapshot-endpoint`
/// and `--snapshot-bucket` replace.
const STORAGE_LINE: &str = "# snapshotStorage: { endpoint: https://objects.example.com, bucket: acme-ate-snapshots, region: us-east-1 }\n";

/// The charter's `snapshotStorage` line for these flags, checked as the
/// charter checks it; none without them.
fn storage_line(args: &SnapshotStorageArgs) -> anyhow::Result<Option<String>> {
    let (Some(endpoint), Some(bucket)) = (&args.snapshot_endpoint, &args.snapshot_bucket) else {
        return Ok(None);
    };
    let endpoint = StorageEndpoint::parse(endpoint)
        .map_err(anyhow::Error::msg)
        .context("--snapshot-endpoint")?;
    let bucket = BucketName::parse(bucket)
        .map_err(anyhow::Error::msg)
        .context("--snapshot-bucket")?;
    let region = match &args.snapshot_region {
        Some(region) => format!(
            ", region: {}",
            StorageRegion::parse(region)
                .map_err(anyhow::Error::msg)
                .context("--snapshot-region")?
        ),
        None => String::new(),
    };
    Ok(Some(format!(
        "snapshotStorage: {{ endpoint: \"{endpoint}\", bucket: {bucket}{region} }}\n"
    )))
}

/// The files `init` writes, by path, filled in for these arguments and the
/// charter's snapshot bucket.
pub fn files_with_storage(
    args: &Init,
    storage: &SnapshotStorageArgs,
) -> anyhow::Result<Vec<(String, String)>> {
    storage_line(storage)?;
    let mut files = files_from(args)?;
    let (_, charter) = &mut files[0];
    *charter = charter_with_storage(charter, storage)?;
    Ok(files)
}

/// The charter `init` writes, with its `snapshotStorage` line for the
/// bucket `storage` names, or as it is without one.
pub fn charter_with_storage(
    charter: &str,
    storage: &SnapshotStorageArgs,
) -> anyhow::Result<String> {
    let Some(line) = storage_line(storage)? else {
        return Ok(charter.to_owned());
    };
    if !charter.contains(STORAGE_LINE) {
        bail!("the charter template no longer has the line --snapshot-endpoint fills");
    }
    Ok(charter.replacen(STORAGE_LINE, &line, 1))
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
    let charter = match report {
        Some((text, name)) => from_preflight(&fill(CHARTER), text, name)?,
        None => fill(CHARTER),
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
    let args = &command.init;
    for (path, content) in files_with_storage(args, &command.snapshot_storage)? {
        let target = args.repo.join(&path);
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
struct Registry {
    repository: String,
}

const REUSE_BLOCK: &str = "# What Tenir must reuse, for example { gitops: argo-cd, registry: ghcr.io/acme/agents }.\nmustReuse: {}\n";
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
    if let Some(registry) = &report.observed.registry {
        let path = RegistryPath::parse(&registry.repository)
            .map_err(anyhow::Error::msg)
            .context("the registry in the preflight report")?;
        reuse.push(format!("registry: {path}"));
    }
    let reuse_line = format!("mustReuse: {{ {} }}", reuse.join(", "));
    let reuse_line = if reuse.is_empty() {
        "mustReuse: {}".to_owned()
    } else {
        reuse_line
    };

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

    Ok(charter
        .replacen(FIRST_FIELD, &format!("{note}{FIRST_FIELD}"), 1)
        .replacen(REUSE_BLOCK, &format!("{reuse_note}\n{reuse_line}\n"), 1))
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
