// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir install`: the bootstrap manifests, the only objects a person
//! applies by hand. They are the `tenir` pack's, and for a cluster without a
//! GitOps engine the `argo-cd` pack's, rendered by the renderer that renders
//! the record, so that the record holds the same objects under `system/`
//! afterwards. Then placeholders for the credentials, which no record holds.
//! With `--apply`, Tenir applies them itself, through the person's own
//! kubeconfig, as `kubectl apply --server-side` would.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Context;
use serde_json::Value;
use tenir_packs::needs::MODEL_DOOR;
use tenir_packs::render::{ArgoCd, render_bootstrap};
use tenir_record::charter::Charter;
use tenir_record::platform::{Component, Parameter, Platform, PlatformKind};
use tenir_record::{Name, RecordPath, Snapshot, Version};

use super::snapshot_storage::shell_word;

/// The second namespace of Agent Substrate's, whose name its installer
/// fixes.
pub(crate) const POD_CERTIFICATES: &str = "podcertificate-controller-system";

/// The guide to an empty cluster, for a person who has the program alone.
pub(crate) const UNINSTALLING: &str =
    "https://github.com/tenir-dev/tenir/blob/main/docs/guides/uninstalling.md";

const SECRETS: &str = include_str!("../../assets/install/secrets.yaml");
const ARGO_CD_REPOSITORY: &str = include_str!("../../assets/install/argo-cd-repository.yaml");

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Gitops {
    /// Argo CD is already on the cluster.
    ArgoCd,
    /// The cluster has no GitOps engine: install Argo CD.
    None,
}

#[derive(Debug, clap::Args)]
pub struct Install {
    /// The cluster's name in the record.
    #[arg(long)]
    pub cluster: String,
    /// The record repository on GitHub, as owner/name; or its address, as
    /// the GitOps engine clones it, such as `https://github.com/acme/record.git`.
    #[arg(
        long,
        value_name = "OWNER/NAME",
        alias = "repository",
        required_unless_present = "uninstall"
    )]
    pub record: Option<String>,
    /// The GitOps engine already on the cluster.
    #[arg(long, value_enum, default_value_t = Gitops::None)]
    pub gitops: Gitops,
    /// The keeper's image. By default, this release's.
    #[arg(long)]
    pub image: Option<String>,
    /// Where the keeper and its Jobs reach a registry other than by its own
    /// name, as <registry>=http://<host> or <registry>=https://<host>, such
    /// as localhost:5001=http://kind-registry:5000. Repeat for more.
    #[arg(long)]
    pub registry_endpoint: Vec<tenir_oci::wrap::Endpoint>,
    /// The keeper reads the registry with the Secret tenir-registry-read, in
    /// its namespace, and never without it: it waits for the Secret, and asks
    /// the registry nothing as anyone. Make the Secret before the keeper.
    #[arg(long)]
    pub registry_read: bool,
    /// The record's charter, such as charter/lab.yaml. When it names its
    /// registry, the keeper reads with that registry's Secret and Tenir's
    /// service accounts name its pull secret, as the record renders them
    /// afterwards. Tenir writes none of them: make them before the keeper.
    /// When it allows models or services, the cluster's own Argo CD also gets
    /// the project and the application that apply them.
    #[arg(long, value_name = "FILE")]
    pub charter: Option<PathBuf>,
    /// The charter's registry, when onboarding has it before the charter
    /// is a file.
    #[arg(skip)]
    pub registry: Option<tenir_record::charter::Registry>,
    /// Print what to delete, in order, to remove Tenir, and what stays.
    #[arg(long, conflicts_with = "apply")]
    pub uninstall: bool,
    /// Apply the manifests to the cluster instead of printing them, with your
    /// own kubeconfig's credentials: server-side, as the field manager tenir,
    /// namespaces and resource definitions first, then, once the definitions
    /// are established, the Secrets, and the rest after them. A Secret that is there already is left as
    /// it is. Running it again changes nothing.
    #[arg(long, requires = "context")]
    pub apply: bool,
    /// The kubeconfig context of the cluster to apply to, such as kind-lab.
    #[arg(long, requires = "apply")]
    pub context: Option<String>,
    /// The kubeconfig file. Without it, $KUBECONFIG or ~/.kube/config, as
    /// kubectl reads them.
    #[arg(long, value_name = "FILE", requires = "apply")]
    pub kubeconfig: Option<PathBuf>,
}

impl Install {
    /// The record's address, as the GitOps engine clones it: `owner/name` is
    /// GitHub's, and an address stays as it was given.
    fn address(&self) -> Option<String> {
        let given = self.record.as_ref()?;
        Some(match super::on::repository(given) {
            Ok(name) if !given.contains("://") => format!("https://github.com/{name}.git"),
            _ => given.clone(),
        })
    }
}

/// `tenir install`'s flags: [`Install`]'s, which onboarding fills too.
/// Tenir writes no Secret for the snapshot store: ops make the one the
/// charter's snapshotStorage names.
#[derive(Debug, clap::Args)]
pub struct InstallCommand {
    #[command(flatten)]
    pub install: Install,
}

pub fn run(command: &InstallCommand) -> anyhow::Result<ExitCode> {
    let args = &command.install;
    if args.uninstall {
        print!("{}", uninstall(args)?);
        return Ok(ExitCode::SUCCESS);
    }
    if args.apply {
        return apply(args);
    }
    print!("{}", manifests(args)?);
    if args.gitops == Gitops::None {
        eprintln!(
            "Apply this twice: the first pass creates Argo CD's resource definitions, which its projects and applications need."
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// Applies the manifests to the cluster of `--context`.
fn apply(args: &Install) -> anyhow::Result<ExitCode> {
    let manifests = manifests(args)?;
    let context = args.context.as_deref().context("--apply needs --context")?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    let applied = runtime.block_on(async {
        let (client, server) = super::apply::client(args.kubeconfig.as_deref(), context).await?;
        eprintln!(
            "Applying Tenir {}'s bootstrap manifests to the context {context}, {server}, as the field manager {}.",
            env!("CARGO_PKG_VERSION"),
            super::apply::FIELD_MANAGER
        );
        super::apply::apply(&client, &manifests, super::apply::WAIT).await
    })?;
    let waited = applied.waited_ms as f64 / 1000.0;
    println!(
        "{} objects: {} applied, {} unchanged, {} left as they were; waited {waited:.1}s for {} resource definitions.",
        applied.objects,
        applied.applied,
        applied.unchanged,
        applied.kept.len(),
        applied.definitions
    );
    for kept in &applied.kept {
        println!("Left as it is, since it is there already: {kept}.");
    }
    Ok(ExitCode::SUCCESS)
}

/// A pack's namespace, as its parameter's default names it.
pub(crate) fn namespace(packs: &tenir_packs::Index, pack: &str) -> String {
    packs
        .get(pack)
        .and_then(|p| p.parameters.iter().find(|x| x.name == "namespace"))
        .and_then(|x| x.default.clone())
        .unwrap_or_default()
}

/// The Secret that Argo CD reads the record with. A Secret of this name that
/// is for another repository is not Tenir's to delete.
pub(crate) const RECORD_SECRET: &str = "tenir-record-repository";

/// Whether two addresses are of one repository, whose name GitHub reads
/// without its case, and with or without `.git`.
pub(crate) fn same_repository(one: &str, other: &str) -> bool {
    !bare(one).is_empty() && bare(one).eq_ignore_ascii_case(bare(other))
}

fn bare(url: &str) -> &str {
    let url = url.trim().trim_end_matches('/');
    url.strip_suffix(".git").unwrap_or(url)
}

/// What a removal takes off the cluster, as a person knows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Part {
    /// Argo CD's applications and projects of the record.
    Applications,
    /// The Secret Argo CD read the record with, which holds the key of
    /// Tenir's GitHub App.
    Key,
    /// The keeper, in Tenir's namespace.
    Keeper,
    /// What the keeper may do outside its namespace.
    Rights,
}

/// Objects that go together: one command for a person, one or more requests
/// for `tenir onboard down`.
#[derive(Debug)]
pub(crate) struct Removal {
    pub part: Part,
    pub api_version: &'static str,
    /// The kinds, each with its resource's name, in the order they go.
    pub kinds: &'static [(&'static str, &'static str)],
    pub namespace: Option<String>,
    pub names: Vec<String>,
}

impl Removal {
    /// The command that deletes them all, such as `kubectl -n argocd delete
    /// role tenir-keeper-pin --ignore-not-found`.
    fn command(&self) -> String {
        let namespace = self
            .namespace
            .as_ref()
            .map(|n| format!("-n {n} "))
            .unwrap_or_default();
        let kinds: Vec<String> = self.kinds.iter().map(|(k, _)| k.to_lowercase()).collect();
        format!(
            "kubectl {namespace}delete {} {} --ignore-not-found",
            kinds.join(","),
            self.names.join(" ")
        )
    }

    /// The command for the record's Secret, which deletes it only when it is
    /// for `repository`. It prints nothing of what the Secret holds.
    fn command_for(&self, repository: Option<&str>) -> String {
        let url = bare(repository.unwrap_or("https://github.com/<owner>/<record>"));
        let namespace = self.namespace.as_deref().unwrap_or_default();
        format!(
            "if kubectl -n {namespace} get secret {RECORD_SECRET} --ignore-not-found -o go-template='{{{{.data.url | base64decode}}}}' | grep -qixF -e {} -e {}; then {}; fi",
            shell_word(url),
            shell_word(&format!("{url}.git")),
            self.command()
        )
    }
}

/// Everything that removes Tenir from a cluster, in order: what `tenir
/// install --uninstall` prints, and what `tenir onboard down` deletes. Argo
/// CD stops applying the record first, so that it puts nothing back.
pub(crate) fn removals() -> anyhow::Result<Vec<Removal>> {
    const ARGO_CD: &str = "argoproj.io/v1alpha1";
    const RBAC: &str = "rbac.authorization.k8s.io/v1";
    let packs = super::packs()?;
    let argo = namespace(&packs, "argo-cd");
    let tenir = namespace(&packs, "tenir");
    // The one for models is there on a platform that has KServe, and the one
    // for services where the charter allows them.
    let every = || {
        [
            "tenir-system",
            "tenir-apps",
            "tenir-serving",
            "tenir-models",
            "tenir-services",
        ]
        .map(str::to_owned)
    };
    Ok(vec![
        Removal {
            part: Part::Applications,
            api_version: ARGO_CD,
            kinds: &[("Application", "applications")],
            namespace: Some(argo.clone()),
            names: every().into(),
        },
        Removal {
            part: Part::Applications,
            api_version: ARGO_CD,
            kinds: &[("AppProject", "appprojects")],
            namespace: Some(argo.clone()),
            names: every().into(),
        },
        // Only once Argo CD follows nothing of the record.
        Removal {
            part: Part::Key,
            api_version: "v1",
            kinds: &[("Secret", "secrets")],
            namespace: Some(argo.clone()),
            names: vec![RECORD_SECRET.to_owned()],
        },
        Removal {
            part: Part::Rights,
            api_version: RBAC,
            kinds: &[("RoleBinding", "rolebindings"), ("Role", "roles")],
            namespace: Some(argo),
            names: vec!["tenir-keeper-pin".to_owned()],
        },
        Removal {
            part: Part::Keeper,
            api_version: "v1",
            kinds: &[("Namespace", "namespaces")],
            namespace: None,
            names: vec![tenir],
        },
        Removal {
            part: Part::Rights,
            api_version: RBAC,
            kinds: &[
                ("ClusterRoleBinding", "clusterrolebindings"),
                ("ClusterRole", "clusterroles"),
            ],
            namespace: None,
            names: vec!["tenir-reader".to_owned()],
        },
    ])
}

/// What to delete, in order, to remove Tenir from a cluster, and what stays.
/// Removing Tenir stops the keeping, not the work.
pub fn uninstall(args: &Install) -> anyhow::Result<String> {
    let cluster =
        Name::new(args.cluster.as_str()).map_err(|e| anyhow::anyhow!("--cluster: {e}"))?;
    let packs = super::packs()?;
    let argo = namespace(&packs, "argo-cd");
    let (mut following, mut keeping) = (String::new(), String::new());
    let mut keeper = false;
    for removal in removals()? {
        // The keeper's namespace begins the second step.
        keeper |= removal.part == Part::Keeper;
        let step = if keeper { &mut keeping } else { &mut following };
        if removal.part == Part::Key {
            step.push_str(
                "# The Secret Argo CD read the record with, which holds the private key of the\n\
                 # GitHub App: it goes only when it is for this record.\n",
            );
            if args.record.is_none() {
                step.push_str(
                    "# Put your record in place of <owner>/<record>, or give --record.\n",
                );
            }
            step.push_str(&removal.command_for(args.address().as_deref()));
        } else {
            step.push_str(&removal.command());
        }
        step.push('\n');
    }
    let argo_stays = match args.gitops {
        Gitops::ArgoCd => format!(
            "# - Argo CD, in {argo}, as it was before Tenir. It no longer applies the record."
        ),
        Gitops::None => format!(
            "# - Argo CD, in {argo}, which Tenir installed because the cluster had none. It no\n#   longer applies the record; remove it as Argo CD's own guide says if nothing\n#   else uses it."
        ),
    };
    Ok(format!(
        "# Removing Tenir from cluster {cluster}. Tenir keeps the platform; it does not\n\
         # run the work. These commands stop the keeping and leave the work running.\n\
         # Run them in order, with kubectl pointed at the cluster.\n\
         \n\
         # 1. Argo CD stops applying the record. Its applications carry no finalizer,\n\
         #    so the objects they applied stay as they are.\n\
         {following}\
         \n\
         # 2. The keeper, its settings, its Secrets and its accounts.\n\
         {keeping}\
         \n\
         # What stays, and keeps working:\n\
         # - The scheduled runs: each workload's CronJob in its team's runs namespace,\n\
         #   tenir-runs-<team>, with the run driver's account and its access to AX. A run\n\
         #   by hand: kubectl -n tenir-runs-<team> create job <name>-now --from=cronjob/<name>\n\
         # - Where a team has an agent placed: the door, in tenir-door; in\n\
         #   tenir-runs-<team>, the team's session driver, its lease and accounts,\n\
         #   the agents' files and the keeper's right to try agents there\n\
         #   (tenir-keeper-trial); the driver's reader in the worker pool's namespace;\n\
         #   and, cluster-wide, the guard on that right. The agents placed and let in\n\
         #   keep answering their callers. Changes merged to the record no longer\n\
         #   reach them, and an agent still marked to be tried serves nobody.\n\
         # - Agent Substrate, AX, the worker pool and the credential provider's policy,\n\
         #   as the record last rendered them, with one cluster-wide grant:\n\
         #   tenir-agent-substrate-installer, which binds cluster-admin to\n\
         #   tenir-install's agent-substrate-installer for Agent Substrate's install\n\
         #   and upgrade Jobs. Delete it, and the tenir-install namespace, once\n\
         #   nothing will install or upgrade Agent Substrate again.\n\
         # - Where the platform has KServe: the models in tenir-models-<team>, which\n\
         #   keep answering their callers and keep their GPUs; the door in front of\n\
         #   them in tenir-models; and KServe, and the cert-manager, the Prometheus\n\
         #   and the KEDA that Tenir installed for them. Keep cert-manager: it renews\n\
         #   the door's certificate.\n\
         # - Where a team has a service placed: in tenir-services-<team>, its copies and\n\
         #   what scales them, its addresses, its network policies and the CronJob\n\
         #   <name>-check, which goes on checking it; the keeper's right to prove a\n\
         #   version there (tenir-keeper-services); and, cluster-wide, the guard on\n\
         #   that right. The services keep answering their callers.\n\
         {argo_stays}\n\
         # - The grants the platform gave the keeper's account, tenir-keeper-egress-log\n\
         #   and the trial access in the worker pool's namespace. They name an account\n\
         #   that is gone.\n\
         # - The record repository. Its platform/{cluster}/REBUILD.md rebuilds the\n\
         #   platform on an empty cluster without Tenir.\n\
         # To remove what stays too: {UNINSTALLING}\n\
         #\n\
         # What stops: proofs, repairs, decisions, notifications, drafts and their\n\
         # retirement, and runs on demand with `tenir run`.\n"
    ))
}

pub fn manifests(args: &Install) -> anyhow::Result<String> {
    let charter = args
        .charter
        .as_deref()
        .map(super::preflight::read_charter)
        .transpose()?;
    let allowed = Allowed {
        models: charter.as_ref().is_some_and(super::serves_models),
        services: charter
            .as_ref()
            .is_some_and(tenir_packs::needs::applies_services),
    };
    manifests_for(args, charter, allowed)
}

/// What a charter allows that Argo CD applies through an application of its
/// own.
#[derive(Debug, Clone, Copy, Default)]
struct Allowed {
    models: bool,
    services: bool,
}

/// The manifests for `charter`, the one that `args` name, which allows what
/// `allowed` says.
fn manifests_for(
    args: &Install,
    charter: Option<Charter>,
    allowed: Allowed,
) -> anyhow::Result<String> {
    let cluster =
        Name::new(args.cluster.as_str()).map_err(|e| anyhow::anyhow!("--cluster: {e}"))?;
    let repository = args.address();
    let repository = repository
        .as_deref()
        .context("--record names the record repository")?;
    let packs = super::packs()?;
    let text = |s: &str| Parameter::Text(s.to_owned());
    let mut tenir = BTreeMap::from([("recordRepository".to_owned(), text(repository))]);
    if let Some(image) = &args.image {
        tenir.insert("image".to_owned(), text(image));
    }
    if !args.registry_endpoint.is_empty() {
        let endpoints: Vec<String> = args
            .registry_endpoint
            .iter()
            .map(ToString::to_string)
            .collect();
        tenir.insert("registryEndpoints".to_owned(), text(&endpoints.join(",")));
    }
    if args.registry_read {
        tenir.insert("registryRead".to_owned(), text("required"));
    }
    let mut components = vec![component(
        "tenir",
        &packs,
        tenir,
        "Tenir keeps this cluster.",
    )?];
    // Argo CD's projects and applications reach the cluster either way: on
    // a cluster that has its own Argo CD, they are all of the pack that is
    // applied, and Argo CD itself is left as it is.
    let mut argo = BTreeMap::from([("recordRepository".to_owned(), text(repository))]);
    // Tenir's own Argo CD gets the services' two from the record, as it gets
    // the models'.
    if allowed.services && args.gitops == Gitops::ArgoCd {
        argo.insert("services".to_owned(), Parameter::Flag(true));
    }
    components.push(component(
        "argo-cd",
        &packs,
        argo,
        "The cluster had no GitOps engine.",
    )?);
    // Tenir's own Argo CD gets the models' project and application from the
    // record, once the cluster can serve a model. One that the cluster had
    // gets them here: with the door in front of models on the platform, the
    // pack renders them. The door itself comes with the record.
    if allowed.models && args.gitops == Gitops::ArgoCd {
        components.push(component(
            MODEL_DOOR,
            &packs,
            BTreeMap::new(),
            "The charter allows models.",
        )?);
    }
    let mut record = Snapshot::default();
    record.platforms.insert(
        cluster.clone(),
        Platform {
            kind: PlatformKind::Platform,
            version: Version::V1alpha1,
            cluster: cluster.clone(),
            release: env!("CARGO_PKG_VERSION").to_owned(),
            build: None,
            components,
            workloads: Vec::new(),
            agents: Vec::new(),
            models: Vec::new(),
            retired_models: Vec::new(),
            former_callers: Vec::new(),
            services: Vec::new(),
        },
    );
    let registry = args
        .registry
        .clone()
        .or_else(|| charter.and_then(|charter| charter.registry));
    let tree = render_bootstrap(&record, &cluster, &packs, &ArgoCd, registry.as_ref()).map_err(
        |errors| {
            let lines: Vec<String> = errors.iter().map(ToString::to_string).collect();
            anyhow::anyhow!("rendering the bootstrap manifests: {}", lines.join("; "))
        },
    )?;
    let mut objects: Vec<Value> = Vec::new();
    for (path, bytes) in &tree.files {
        if !matches!(path, RecordPath::Generated { .. }) {
            continue;
        }
        let own_argo = path.to_string().contains("/system/argo-cd/")
            && !path.to_string().ends_with("/projects.yaml")
            && !path.to_string().ends_with("/applications.yaml");
        if args.gitops == Gitops::ArgoCd && own_argo {
            continue;
        }
        let bootstrap = ["/system/argo-cd/", "/system/tenir/"];
        if !bootstrap.iter().any(|tree| path.to_string().contains(tree)) {
            continue;
        }
        let text = std::str::from_utf8(bytes).with_context(|| format!("{path}"))?;
        let mut documents: Vec<Value> =
            serde_saphyr::from_multiple(text).with_context(|| format!("reading {path}"))?;
        // An Argo CD that Tenir reuses never applies the record's own render
        // of the applications, which would drop the limit once the platform
        // is built: so it has Argo CD's own retries from the start. The
        // services' own way to try again has no such limit.
        if args.gitops == Gitops::ArgoCd {
            for document in &mut documents {
                if document["kind"] == "Application"
                    && document["metadata"]["name"] != "tenir-services"
                    && let Some(policy) = document
                        .pointer_mut("/spec/syncPolicy")
                        .and_then(Value::as_object_mut)
                {
                    policy.remove("retry");
                }
            }
        }
        objects.extend(documents.into_iter().filter(|d| !d.is_null()));
    }
    objects.sort_by_key(|o| priority(o["kind"].as_str().unwrap_or_default()));
    let mut out = format!(
        "# Tenir {}'s bootstrap manifests for cluster {cluster}. Apply them once.\n",
        env!("CARGO_PKG_VERSION")
    );
    // The Secrets come right after the namespaces and the resource
    // definitions, so that no pod starts before the Secrets it mounts.
    let early = objects
        .iter()
        .take_while(|o| priority(o["kind"].as_str().unwrap_or_default()) < 2)
        .count();
    let (first, rest) = objects.split_at(early);
    let print = |objects: &[Value], out: &mut String| -> anyhow::Result<()> {
        for object in objects {
            out.push_str("---\n");
            out.push_str(&serde_saphyr::to_string(object).context("writing YAML")?);
        }
        Ok(())
    };
    print(first, &mut out)?;
    out.push_str("---\n");
    out.push_str(&SECRETS.replace("__NAMESPACE__", &namespace(&packs, "tenir")));
    out.push_str("---\n");
    out.push_str(
        &ARGO_CD_REPOSITORY
            .replace("__ARGOCD_NAMESPACE__", &namespace(&packs, "argo-cd"))
            .replace("__REPOSITORY__", repository),
    );
    print(rest, &mut out)?;
    Ok(out)
}

fn component(
    pack: &str,
    packs: &tenir_packs::Index,
    parameters: BTreeMap<String, Parameter>,
    reason: &str,
) -> anyhow::Result<Component> {
    let found = packs
        .get(pack)
        .with_context(|| format!("this release carries no {pack} pack"))?;
    Ok(Component {
        name: found.name.clone(),
        pack: found.name.clone(),
        version: found.pin.version().to_owned(),
        parameters,
        reason: reason.to_owned(),
        workloads: Vec::new(),
        pin: None,
        change: None,
    })
}

/// The order of a first apply: namespaces, then resource definitions, then
/// the Secrets, which are no manifests of a pack's, then what uses them, and Argo CD's own resources last.
fn priority(kind: &str) -> u8 {
    match kind {
        "Namespace" => 0,
        "CustomResourceDefinition" => 1,
        "ServiceAccount" | "ClusterRole" | "Role" => 2,
        "ClusterRoleBinding" | "RoleBinding" => 3,
        "AppProject" => 5,
        "Application" => 6,
        _ => 4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MODELS: Allowed = Allowed {
        models: true,
        services: false,
    };
    const SERVICES: Allowed = Allowed {
        models: false,
        services: true,
    };

    fn objects(gitops: Gitops, allowed: Allowed) -> Vec<(String, String)> {
        let args = Install {
            cluster: "lab".into(),
            record: Some("https://git.example.com/acme/record.git".into()),
            gitops,
            image: None,
            registry_endpoint: Vec::new(),
            registry_read: false,
            charter: None,
            registry: None,
            uninstall: false,
            apply: false,
            context: None,
            kubeconfig: None,
        };
        let text = manifests_for(&args, None, allowed).expect("the manifests");
        let documents: Vec<Value> = serde_saphyr::from_multiple(&text).expect("YAML");
        documents
            .iter()
            .filter(|d| !d.is_null())
            .map(|d| {
                let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
                (text(&d["kind"]), text(&d["metadata"]["name"]))
            })
            .collect()
    }

    /// An Argo CD that the cluster had gets the two applications for models
    /// with the other two: nothing in the record brings it there.
    #[test]
    fn a_reused_argo_cd_gets_the_applications_for_models_when_the_charter_allows_a_model() {
        let without = objects(Gitops::ArgoCd, Allowed::default());
        let with = objects(Gitops::ArgoCd, MODELS);
        let more: Vec<&(String, String)> = with.iter().filter(|o| !without.contains(o)).collect();
        let owned = |kind: &str, name: &str| (kind.to_owned(), name.to_owned());
        assert_eq!(
            more,
            [
                &owned("AppProject", "tenir-serving"),
                &owned("AppProject", "tenir-models"),
                &owned("Application", "tenir-serving"),
                &owned("Application", "tenir-models"),
            ]
        );
        assert_eq!(with.len(), without.len() + 4);
    }

    #[test]
    fn a_reused_argo_cd_gets_the_application_for_services_when_the_charter_allows_one() {
        let without = objects(Gitops::ArgoCd, Allowed::default());
        let with = objects(Gitops::ArgoCd, SERVICES);
        let more: Vec<&(String, String)> = with.iter().filter(|o| !without.contains(o)).collect();
        assert_eq!(
            more,
            [
                &("AppProject".to_owned(), "tenir-services".to_owned()),
                &("Application".to_owned(), "tenir-services".to_owned()),
            ]
        );
    }

    /// Tenir's own Argo CD gets them from the record: the models' with KServe,
    /// and the services' with the first build.
    #[test]
    fn tenir_s_own_argo_cd_is_installed_the_same_whatever_the_charter_allows() {
        for allowed in [MODELS, SERVICES] {
            assert_eq!(
                objects(Gitops::None, allowed),
                objects(Gitops::None, Allowed::default())
            );
        }
    }
}
