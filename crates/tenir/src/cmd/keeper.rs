// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir keeper`: the keeper, in the cluster. It reads its settings from
//! the environment the tenir pack gives it, signs in to GitHub as Tenir's
//! app with the key mounted from its Secret, holds the keeper's lease, ticks,
//! and serves `/healthz`, `/metrics` and `/status`.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, SystemTime};

use anyhow::{Context, bail};
use k8s_openapi::api::storage::v1::StorageClass;
use tenir_cluster::gitops::argo::ArgoCd;
use tenir_cluster::lease::{LeaseConfig, Taken};
use tenir_cluster::{Reader, Scope, Writer};
use tenir_githost::github::{App, Config, GitHub};
use tenir_githost::repo::Identity;
use tenir_keeper::checks::platform::PlatformChecks;
use tenir_keeper::checks::probe::{Canary, KubeProbe};
use tenir_keeper::checks::run::ClusterRunChecks;
use tenir_keeper::checks::scenario::{ClusterScenarios, Router};
use tenir_keeper::r#loop::run as run_loop;
use tenir_keeper::plan::Inputs;
use tenir_keeper::run::PoolLogs;
use tenir_keeper::trial::{ClusterTrials, TrialSettings};
use tenir_keeper::{Keeper as Core, Shared};
use tenir_record::Name;

#[derive(Debug, clap::Args)]
pub struct Keeper {
    /// How often the keeper looks at the record, in seconds.
    #[arg(long, env = "TENIR_TICK_SECONDS", default_value_t = 30)]
    pub tick: u64,
    /// How long the version before of a model stays up without callers once
    /// another one answers every call, in seconds. A test run may shorten it, and
    /// the entry of the switch in the changelog says so then.
    #[arg(
        long,
        env = "TENIR_MODEL_HOLD_SECONDS",
        default_value_t = tenir_keeper::model::held::HOLDS_FOR.as_secs()
    )]
    pub model_hold: u64,
    /// Where the endpoints listen.
    #[arg(long, env = "TENIR_LISTEN", default_value = "0.0.0.0:8080")]
    pub listen: SocketAddr,
    /// Where the engine jobs' endpoints listen, apart from the others: an
    /// engine Job's pod may reach this port of the keeper and no other.
    #[arg(long, env = "TENIR_ENGINE_LISTEN", default_value = "0.0.0.0:8081")]
    pub engine_listen: SocketAddr,
    /// The token of the agent that answers in Slack, from a mounted Secret.
    /// Without it, the agent's questions on the engine's port are refused.
    #[arg(
        long,
        env = "TENIR_AGENT_TOKEN_FILE",
        default_value = "/var/run/secrets/tenir/agent/token"
    )]
    pub agent_token_file: PathBuf,
    /// The token of Tenir's Slack process, from a mounted Secret. Without
    /// it, nothing asked for in Slack is prepared.
    #[arg(
        long,
        env = "TENIR_SLACK_TOKEN_FILE",
        default_value = "/var/run/secrets/tenir/slack-keeper/token"
    )]
    pub slack_token_file: PathBuf,
    /// The token of Tenir's console, from a mounted Secret. Without it, the
    /// console reads no matter, no log and no record, and nothing asked for
    /// in it is prepared.
    #[arg(
        long,
        env = "TENIR_CONSOLE_TOKEN_FILE",
        default_value = "/var/run/secrets/tenir/console-keeper/token"
    )]
    pub console_token_file: PathBuf,
    /// Where the keeper keeps its working copy of the record.
    #[arg(long, env = "TENIR_WORKDIR", default_value = "/var/lib/tenir/record")]
    pub workdir: PathBuf,
    /// The namespace of the Argo CD that applies the record.
    #[arg(long, env = "TENIR_ARGOCD_NAMESPACE", default_value = "argocd")]
    pub argocd_namespace: String,
    /// AX's address, for the canary task and for AX's objects under ax/.
    #[arg(
        long,
        env = "TENIR_AX_ENDPOINT",
        default_value = "http://ax-server.ax-system.svc:8080"
    )]
    pub ax_endpoint: String,
    /// Where pods reach a registry elsewhere than at its name, such as
    /// localhost:5001=http://kind-registry:5000.
    #[arg(long, env = "TENIR_REGISTRY_ENDPOINTS", value_delimiter = ',')]
    pub registry_endpoint: Vec<tenir_oci::wrap::Endpoint>,
    /// The worker pool whose log holds scenario runs' lines, as the
    /// worker-pool pack names it.
    #[arg(long, default_value = "tenir-workers")]
    pub pool_namespace: String,
    #[arg(long, default_value = "tenir-workers")]
    pub pool: String,
    /// Agent Substrate's namespace, where its router runs.
    #[arg(long, default_value = "ate-system")]
    pub substrate_namespace: String,
    /// The Secret in the keeper's namespace with the engine's model: its
    /// `key`, its OpenAI-compatible `url` and its `model`. Without it the
    /// keeper runs no engine, and does all it does without one.
    #[arg(long, env = "TENIR_ENGINE_MODEL_SECRET")]
    pub engine_model_secret: Option<String>,
    /// The keeper as the engine's jobs reach it.
    #[arg(
        long,
        env = "TENIR_ENGINE_KEEPER",
        default_value = "http://tenir-keeper.tenir-system.svc:8081"
    )]
    pub engine_keeper: String,
    /// Where the keeper looks for newer releases of Tenir, as a registry
    /// repository. Without it, the one its own image comes from.
    #[arg(long, env = "TENIR_RELEASES")]
    pub releases: Option<String>,
    /// A Docker configuration file whose credential lists that repository's
    /// tags, when it is private. Without it, the registry's pull
    /// credentials, where they have an entry for that repository's registry.
    #[arg(long, env = "TENIR_RELEASES_AUTH")]
    pub releases_auth: Option<PathBuf>,
    /// A Docker configuration file with the read credentials of the
    /// charter's registry, read as a file alone: the keeper reads the
    /// placements' wraps, the declared images and, when its own image comes
    /// from that registry, the releases' tags with it. The `tenir` pack
    /// mounts it from the Secret of `--registry-read-secret`, which the user
    /// makes. Without it, or while the Secret is missing where
    /// `--registry-read` does not require it, the releases' credential, or
    /// none. It is looked for on each read, so a Secret that comes or
    /// changes later counts too.
    #[arg(long, env = "TENIR_REGISTRY_AUTH")]
    pub registry_auth: Option<PathBuf>,
    /// `required` when the charter or the install names the Secret of
    /// `--registry-auth`: the keeper then waits three minutes for its file,
    /// and reads nothing from a registry while it is missing.
    #[arg(long, env = "TENIR_REGISTRY_READ", value_enum)]
    pub registry_read: Option<RegistryRead>,
    /// The Secret in Tenir's namespace that holds `--registry-auth`: the
    /// charter's `registry.readSecret`, or else its `registry.pushSecret`.
    #[arg(
        long,
        env = "TENIR_REGISTRY_READ_SECRET",
        default_value = "tenir-registry-read"
    )]
    pub registry_read_secret: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum RegistryRead {
    Required,
}

/// How long the keeper waits from its start for the file of the registry's
/// pull credentials: a pod that started before its Secret gets the file
/// within a minute or two.
const REGISTRY_READ_WAIT: Duration = Duration::from_secs(180);

/// The file the keeper must read the registry with, when the install names
/// its Secret.
fn required(args: &Keeper) -> Option<&PathBuf> {
    args.registry_read.and(args.registry_auth.as_ref())
}

/// What the keeper reads the charter's registry with: the registry's pull
/// credentials, and nothing else where the install requires them. Where it
/// does not, while their file is there, else the releases' credential, else
/// Docker's own file, as a file alone.
fn registry_read(args: &Keeper) -> tenir_oci::registry::CredentialSource {
    use tenir_oci::registry::CredentialSource;
    if let Some(file) = required(args) {
        return CredentialSource::File(file.clone());
    }
    let otherwise = match &args.releases_auth {
        Some(file) => CredentialSource::File(file.clone()),
        None => CredentialSource::DockerConfig,
    };
    match &args.registry_auth {
        Some(file) => CredentialSource::FileElse {
            path: file.clone(),
            otherwise: Box::new(otherwise),
        },
        None => otherwise,
    }
}

/// Where the keeper finds newer releases of Tenir, and what it lists them
/// with: the releases' own credential when one is given, else the registry's
/// pull credentials. Their file counts for the registries it has an entry
/// for and no other, so a repository elsewhere is read as anyone. It is read
/// on each listing, so a Secret that comes or changes later counts too.
fn releases(args: &Keeper, keeper_image: &str) -> tenir_keeper::self_update::RegistryReleases {
    use tenir_oci::registry::CredentialSource;
    let repository = args
        .releases
        .clone()
        .unwrap_or_else(|| tenir_keeper::self_update::repository_of(keeper_image));
    let via = args
        .registry_endpoint
        .iter()
        .find(|e| repository.starts_with(&format!("{}/", e.registry)))
        .map(|e| e.host.clone());
    tenir_keeper::self_update::RegistryReleases {
        repository,
        source: match (&args.releases_auth, &args.registry_auth) {
            (Some(file), _) => CredentialSource::File(file.clone()),
            (None, Some(file)) if required(args).is_some() => CredentialSource::File(file.clone()),
            (None, Some(file)) => CredentialSource::FileWhenThere(file.clone()),
            (None, None) => CredentialSource::None,
        },
        via,
    }
}

/// The storage class the cluster marks as its default.
async fn default_storage_class(reader: &Reader) -> anyhow::Result<Option<String>> {
    let classes = reader
        .list::<StorageClass>(&Default::default())
        .await
        .context("listing storage classes")?;
    Ok(classes.items.into_iter().find_map(|class| {
        let annotations = class.metadata.annotations.unwrap_or_default();
        (annotations
            .get("storageclass.kubernetes.io/is-default-class")
            .map(String::as_str)
            == Some("true"))
        .then_some(class.metadata.name)
        .flatten()
    }))
}

fn var(name: &str) -> anyhow::Result<String> {
    std::env::var(name).with_context(|| format!("{name} is not set"))
}

/// `owner/name` from `https://github.com/owner/name(.git)`.
pub fn repository(url: &str) -> anyhow::Result<(String, String)> {
    let path = url
        .strip_prefix("https://github.com/")
        .with_context(|| format!("{url} is not a GitHub repository URL"))?;
    let path = path.trim_end_matches('/').trim_end_matches(".git");
    match path.split_once('/') {
        Some((owner, name)) if !owner.is_empty() && !name.is_empty() && !name.contains('/') => {
            Ok((owner.to_owned(), name.to_owned()))
        }
        _ => bail!("{url} is not a GitHub repository URL"),
    }
}

pub fn run(args: &Keeper) -> anyhow::Result<ExitCode> {
    let cluster =
        Name::new(var("TENIR_CLUSTER")?).map_err(|e| anyhow::anyhow!("TENIR_CLUSTER: {e}"))?;
    let url = var("TENIR_REPOSITORY")?;
    let host = var("TENIR_GIT_HOST").unwrap_or_else(|_| "github".into());
    if host != "github" {
        bail!("TENIR_GIT_HOST={host}: this release works with GitHub");
    }
    let (owner, repo) = repository(&url)?;
    let app_dir = PathBuf::from(var("TENIR_GITHUB_APP_DIR")?);
    let read = |file: &str| {
        std::fs::read_to_string(app_dir.join(file))
            .map(|s| s.trim().to_owned())
            .with_context(|| format!("reading the GitHub App's {file} from {}", app_dir.display()))
    };
    let app = App {
        id: read("app-id")?,
        installation: read("installation-id")?
            .parse()
            .context("the GitHub App's installation-id is not a number")?,
        private_key_pem: read("private-key.pem")?,
    };
    let github = GitHub::new(Config {
        api: "https://api.github.com".into(),
        remote: format!("https://github.com/{owner}/{repo}.git"),
        owner,
        repo,
        app,
        workdir: args.workdir.clone(),
        identity: Identity {
            name: "tenir[bot]".into(),
            email: "tenir[bot]@users.noreply.github.com".into(),
        },
        check: "tenir/verify".into(),
        check_app: read("verify-app-id")?
            .parse()
            .context("the tenir-verify app's verify-app-id is not a number")?,
        workflow: "tenir-verify.yml".into(),
    });
    let holder = std::env::var("POD_NAME").unwrap_or_else(|_| "tenir-keeper".into());
    let lease = LeaseConfig {
        namespace: std::env::var("POD_NAMESPACE").unwrap_or_else(|_| "tenir-system".into()),
        name: "tenir-keeper".into(),
        holder,
        duration: Duration::from_secs(args.tick.saturating_mul(3).max(30)),
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    runtime.block_on(async {
        let writer = Writer::in_cluster(Scope::tenir())
            .await
            .context("the cluster, from inside")?;
        let shared = Shared::new(cluster.as_str());
        shared.watch_github(github.rate_limit()).await;
        let packs = super::packs()?;
        let asked_config = github_config_for_reading(&github);
        let source = GitHub::new(Config {
            workdir: args.workdir.with_extension("read"),
            ..github_config_for_reading(&github)
        });
        let reader = Reader::in_cluster().context("the cluster, from inside")?;
        let inputs = Inputs {
            keeper_image: std::env::var("TENIR_KEEPER_IMAGE").unwrap_or_else(|_| {
                format!("ghcr.io/tenir-dev/tenir:{}", env!("CARGO_PKG_VERSION"))
            }),
            keeper_identity: "spiffe://cluster.local/ns/tenir-system/sa/tenir-keeper".into(),
            record_repository: url.clone(),
            default_storage_class: default_storage_class(&reader).await?,
            gitops_present: false,
            today: Some(jiff::Timestamp::now().strftime("%Y-%m-%d").to_string()),
            // The keeper carries Tenir itself, as one more component.
            also: vec!["tenir".into()],
            registry_endpoints: args
                .registry_endpoint
                .iter()
                .map(ToString::to_string)
                .collect(),
            registry_read: args.registry_read.is_some(),
            issuer: Default::default(),
            for_models: None,
        };
        let checks = PlatformChecks::new(KubeProbe {
            reader: reader.clone(),
            canary: Canary::new(args.ax_endpoint.clone()),
            substrate: Some(tenir_substrate::control::Config::in_cluster(
                &args.substrate_namespace,
            )),
        });
        let mut trial = TrialSettings::new(inputs.keeper_image.clone(), args.ax_endpoint.clone());
        trial.namespace = lease.namespace.clone();
        trial.endpoints = args.registry_endpoint.clone();
        trial.job_endpoints = args.registry_endpoint.clone();
        trial.registry_read = registry_read(args);
        let trials = ClusterTrials {
            reader: reader.clone(),
            writer: writer.clone(),
            settings: trial,
        };
        let router = Router::in_cluster(&args.substrate_namespace);
        let scenarios = ClusterScenarios {
            ax: args.ax_endpoint.clone(),
            logs: PoolLogs {
                client: reader.read_only_client(),
                namespace: args.pool_namespace.clone(),
                pool: args.pool.clone(),
            },
            exit: packs
                .get("ax")
                .and_then(|pack| pack.exit_record.clone())
                .context("the AX pack names no exit record")?,
            router: router.identity.exists().then_some(router),
            now: jiff::Timestamp::now,
        };
        let mut keeper = Core::new(cluster, github, source, packs)
            .with(ArgoCd::new(&reader).pinning_with(&writer), checks, inputs)
            // The door trusts the issuer the API server names: the keeper
            // reads it with its own account at each tick.
            .with_issuers(std::sync::Arc::new(tenir_keeper::issuer::ClusterIssuer {
                reader: reader.clone(),
            }))
            .with_ax(std::sync::Arc::new(tenir_keeper::ax_sync::AxAt(
                args.ax_endpoint.clone(),
            )))
            .with_trials(std::sync::Arc::new(trials))
            .with_checkpoints(std::sync::Arc::new(
                tenir_keeper::model::reads::ClusterReads {
                    client: reader.read_only_client(),
                    namespace: lease.namespace.clone(),
                },
            ))
            .with_scenarios(std::sync::Arc::new(scenarios))
            .with_run_checks(std::sync::Arc::new(ClusterRunChecks {
                reader: reader.clone(),
                substrate_namespace: args.substrate_namespace.clone(),
            }));
        // The keeper judges each commit on main with the gate's own
        // judgement before Argo CD may apply it, the wraps read from inside
        // the cluster as its Jobs reach the registry.
        let gate_packs = super::packs()?;
        let endpoints = args.registry_endpoint.clone();
        let credentials = registry_read(args);
        keeper.judge = Some(tenir_keeper::accepted::Judge::new(std::sync::Arc::new(
            move |base, head| {
                super::verify::wraps_with(base, head, &gate_packs, &credentials, &endpoints)
            },
        )));
        keeper.sign_in = required(args).map(|file| tenir_keeper::sign_in::SignIn {
            file: file.clone(),
            secret: args.registry_read_secret.clone(),
            until: std::time::Instant::now() + REGISTRY_READ_WAIT,
        });
        keeper.app.namespace = args.argocd_namespace.clone();
        keeper.apps.namespace = args.argocd_namespace.clone();
        keeper.models.namespace = args.argocd_namespace.clone();
        keeper.serving_app.namespace = args.argocd_namespace.clone();
        keeper.services_app.namespace = args.argocd_namespace.clone();
        keeper.holds_for = Duration::from_secs(args.model_hold);
        keeper.ticks_every = Duration::from_secs(args.tick);
        // What models run on is planned only by a build that serves them.
        if tenir_charter::models::SERVED {
            keeper.for_models = Some(std::sync::Arc::new(
                tenir_keeper::for_models::ClusterForModels {
                    reader: reader.clone(),
                    asked: tenir_keeper::for_models::asked(&keeper.packs, &args.argocd_namespace),
                },
            ));
            let on = std::sync::Arc::new(tenir_keeper::model::on_cluster::Cluster {
                reader: reader.clone(),
                writer: writer.clone(),
            });
            shared.asks_models_through(on.clone());
            keeper.placing.on = Some(on);
        }
        // So are services.
        if tenir_charter::services::SERVED {
            keeper.services.on = Some(std::sync::Arc::new(
                tenir_keeper::service::on_cluster::Cluster {
                    reader: reader.clone(),
                    writer: writer.clone(),
                },
            ));
        }
        keeper.releases = Some(std::sync::Arc::new(releases(
            args,
            &keeper.inputs.keeper_image,
        )));
        // The plan's images are looked for in the charter's registry with
        // the credentials the keeper pulls with, as its Jobs reach it.
        keeper.images = Some(std::sync::Arc::new(tenir_keeper::images::RegistryImages {
            credentials: registry_read(args),
            endpoints: args.registry_endpoint.clone(),
        }));
        let runs: std::sync::Arc<dyn tenir_keeper::runs::Runs> =
            std::sync::Arc::new(tenir_keeper::runs::ClusterRuns {
                reader: reader.clone(),
                writer: writer.clone(),
            });
        keeper.runs = Some(runs.clone());
        keeper.notifier = Some(std::sync::Arc::new(tenir_keeper::notify::Notifier {
            webhooks: Box::new(tenir_keeper::notify::SecretWebhooks {
                client: reader.read_only_client(),
                namespace: lease.namespace.clone(),
            }),
            // A webhook that never answers ends in an error.
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(30))
                .build()
                .context("the webhooks' client")?,
            record_url: url.trim_end_matches(".git").to_owned(),
        }));
        let engine = args.engine_model_secret.as_ref().map(|secret| {
            let pending = tenir_keeper::engine_jobs::Pending::default();
            keeper.engine = std::sync::Arc::new(tenir_keeper::engine_jobs::ClusterEngine {
                writer: writer.clone(),
                pending: pending.clone(),
                namespace: lease.namespace.clone(),
                image: keeper.inputs.keeper_image.clone(),
                keeper: args.engine_keeper.clone(),
                model_secret: secret.clone(),
            });
            pending
        });
        let agent_token = std::fs::read_to_string(&args.agent_token_file)
            .ok()
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty());
        let look = tenir_keeper::look::Look {
            shared: shared.clone(),
            client: Some(reader.read_only_client()),
            runs: Some(runs.clone()),
            token: agent_token.as_deref().map(tenir_keeper::look::digest),
        };
        let token = |file: &std::path::Path| {
            std::fs::read_to_string(file)
                .ok()
                .map(|t| t.trim().to_owned())
                .filter(|t| !t.is_empty())
        };
        let callers = tenir_keeper::callers::Callers::new(
            token(&args.slack_token_file).as_deref(),
            token(&args.console_token_file).as_deref(),
        );
        let mut app = tenir_keeper::r#loop::app_with(shared.clone(), Some(runs), callers.clone());
        if callers.any() {
            // Its own working copy, so that preparing a change never meets
            // the keeper's tick in the same directory.
            let desk = std::sync::Arc::new(tenir_keeper::asked::Desk {
                host: GitHub::new(Config {
                    workdir: args.workdir.with_extension("asked"),
                    ..asked_config
                }),
                shared: shared.clone(),
                record_url: Some(url.trim_end_matches(".git").to_owned()),
                callers,
            });
            app = app.merge(tenir_keeper::asked::router(desk));
        }
        let listen = args.listen;
        let server = tokio::spawn(async move {
            let listener = tokio::net::TcpListener::bind(listen).await?;
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = tokio::signal::ctrl_c().await;
                })
                .await
        });
        if engine.is_some() || look.token.is_some() {
            let listen = args.engine_listen;
            let mut app = tenir_keeper::look::router(look);
            if let Some(pending) = engine {
                app = app.merge(tenir_keeper::engine_jobs::router(pending));
            }
            tokio::spawn(async move {
                if let Err(e) = tenir_keeper::r#loop::serve_router(listen, app, async {
                    let _ = tokio::signal::ctrl_c().await;
                })
                .await
                {
                    eprintln!("tenir keeper: the engine's endpoints on {listen}: {e}");
                }
            });
        }
        eprintln!(
            "tenir keeper {} ticks every {}s",
            env!("CARGO_PKG_VERSION"),
            args.tick
        );
        run_loop(
            &keeper,
            Duration::from_secs(args.tick),
            tenir_keeper::r#loop::TICK_LIMIT,
            &shared,
            || async {
                match writer.take_lease(&lease, SystemTime::now()).await {
                    Ok(Taken::Held) => Ok(None),
                    Ok(Taken::ByOther { holder }) => Ok(Some(holder)),
                    Err(e) => Err(format!("the keeper's lease: {e}")),
                }
            },
            super::stopped(),
        )
        .await;
        let _ = writer.release_lease(&lease).await;
        server.abort();
        anyhow::Ok(())
    })?;
    Ok(ExitCode::SUCCESS)
}

/// A second client for reading the record, with its own working copy, so
/// that reading never races the commits the host makes in its own.
fn github_config_for_reading(github: &GitHub) -> Config {
    github.config().clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    const REGISTRY: &str = "registry.invalid:5001";
    const IMAGE: &str = "registry.invalid:5001/acme/tenir:0.7.0@sha256:aa";
    /// `reader:read-pass-word`, as a Docker configuration holds it.
    const PAIR: &str = "cmVhZGVyOnJlYWQtcGFzcy13b3Jk";

    /// A registry that serves the releases behind a sign-in, as Google
    /// Artifact Registry does: a challenge, a token for the read pair, and
    /// the tags for that token.
    async fn registry() -> wiremock::MockServer {
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/token"))
            .and(header("authorization", format!("Basic {PAIR}").as_str()))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "token": "given-for-the-pair" })),
            )
            .mount(&server)
            .await;
        Mock::given(path("/token"))
            .respond_with(ResponseTemplate::new(401))
            .with_priority(8)
            .mount(&server)
            .await;
        let signed = || Mock::given(header("authorization", "Bearer given-for-the-pair"));
        signed()
            .and(path("/v2/acme/tenir/tags/list"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "name": "acme/tenir", "tags": ["0.7.1", "latest"] }),
            ))
            .mount(&server)
            .await;
        signed()
            .and(path("/v2/acme/tenir/manifests/0.7.1"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("docker-content-digest", "sha256:bb")
                    .set_body_string("{}"),
            )
            .mount(&server)
            .await;
        let challenge = format!(
            "Bearer realm=\"{}/token\",service=\"registry.invalid\"",
            server.uri()
        );
        Mock::given(wiremock::matchers::any())
            .respond_with(
                ResponseTemplate::new(401).insert_header("www-authenticate", challenge.as_str()),
            )
            .with_priority(9)
            .mount(&server)
            .await;
        server
    }

    #[derive(clap::Parser)]
    struct Parsed {
        #[command(flatten)]
        keeper: Keeper,
    }

    /// The releases that a keeper with `args` lists, the registry reached at
    /// `server`.
    async fn listed(
        server: &wiremock::MockServer,
        args: &[&str],
    ) -> Result<Vec<tenir_keeper::self_update::Release>, String> {
        use clap::Parser as _;
        use tenir_keeper::self_update::Releases as _;
        let endpoint = format!("{REGISTRY}={}", server.uri());
        let mut all = vec!["keeper", "--registry-endpoint", endpoint.as_str()];
        all.extend(args);
        let parsed = Parsed::try_parse_from(all).expect("the arguments");
        releases(&parsed.keeper, IMAGE).list().await
    }

    fn config(dir: &tempfile::TempDir, name: &str, host: &str, pair: &str) -> String {
        let file = dir.path().join(name);
        let body = serde_json::json!({ "auths": { host: { "auth": pair } } });
        std::fs::write(&file, body.to_string()).unwrap();
        file.display().to_string()
    }

    #[tokio::test]
    async fn releases_in_the_private_registry_are_read_with_its_pull_credentials() {
        // rustls 0.23.48 deprecates ring for its lack of post-quantum key exchange; Tenir keeps ring.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let dir = tempfile::TempDir::new().unwrap();
        let server = registry().await;
        let read = config(&dir, "read.json", REGISTRY, PAIR);
        let found = listed(&server, &["--registry-auth", &read])
            .await
            .expect("the releases are read");
        assert_eq!(
            found,
            [tenir_keeper::self_update::Release {
                version: "0.7.1".into(),
                image: "registry.invalid:5001/acme/tenir:0.7.1@sha256:bb".into(),
            }]
        );
        let asked = server.received_requests().await.unwrap();
        let lists = asked
            .iter()
            .filter(|r| {
                r.url.path().ends_with("/tags/list") && r.headers.contains_key("authorization")
            })
            .count();
        assert_eq!(lists, 1, "the tags are listed once");

        // The releases' own credential comes first.
        let other = config(&dir, "other.json", REGISTRY, "b3RoZXI6b3RoZXI=");
        let refused = listed(
            &server,
            &["--registry-auth", &other, "--releases-auth", &read],
        )
        .await;
        assert!(refused.is_ok(), "{refused:?}");

        // Without credentials, with another registry's, or while the Secret
        // is missing, the repository is read as anyone.
        let elsewhere = config(&dir, "elsewhere.json", "ghcr.io", PAIR);
        for args in [
            &[][..],
            &["--registry-auth", &elsewhere],
            &["--registry-auth", "/nowhere/.dockerconfigjson"],
        ] {
            let why = listed(&server, args).await.expect_err("it is private");
            assert!(why.contains("tags"), "{why}");
            assert!(!why.contains(PAIR) && !why.contains("read-pass"), "{why}");
        }
        for request in &server.received_requests().await.unwrap() {
            assert!(
                request.url.path() == "/token" || !format!("{:?}", request.headers).contains(PAIR),
                "{request:?}"
            );
        }
    }

    /// A Secret that comes after the pod: while its file is missing, a keeper
    /// that must read with it asks the registry nothing, neither for the
    /// releases nor for an image, and reads once the file is there. A keeper
    /// of an install that names no such Secret reads as anyone, until then.
    #[tokio::test]
    async fn a_required_file_that_is_missing_is_never_an_anonymous_read() {
        use clap::Parser as _;
        // rustls 0.23.48 deprecates ring for its lack of post-quantum key exchange; Tenir keeps ring.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("late.json").display().to_string();
        for required in [true, false] {
            let server = registry().await;
            let digest = serve(&server, "acme/agent", &["app"]).await;
            let image = format!("{REGISTRY}/acme/agent@{digest}");
            let endpoint = format!("{REGISTRY}={}", server.uri());
            let mut args = vec![
                "keeper",
                "--registry-endpoint",
                &endpoint,
                "--registry-auth",
                &path,
            ];
            if required {
                args.extend(["--registry-read", "required"]);
            }
            let keeper = Parsed::try_parse_from(args).expect("the arguments").keeper;
            assert_eq!(super::required(&keeper).is_some(), required);
            // The source is taken once, as the keeper takes it at its start.
            let source = registry_read(&keeper);
            let read = async || {
                tenir_oci::inspect(&image, "arm64", &source, &keeper.registry_endpoint).await
            };
            let list = async || {
                use tenir_keeper::self_update::Releases as _;
                releases(&keeper, IMAGE).list().await
            };
            let why = read().await.expect_err("no credentials").to_string();
            let listed = list().await.expect_err("no credentials");
            let asked = server.received_requests().await.unwrap().len();
            if required {
                assert!(why.contains("cannot be read: entity not found"), "{why}");
                assert!(listed.contains("cannot be read"), "{listed}");
                assert_eq!(asked, 0, "the registry was asked as anyone");
            } else {
                assert!(asked > 0);
            }
            config(&dir, "late.json", REGISTRY, PAIR);
            read().await.expect("the file is there");
            list().await.expect("the file is there");
            std::fs::remove_file(&path).unwrap();
        }
    }

    /// An image's manifest or config, and its digest.
    fn document(value: &serde_json::Value) -> (String, String) {
        use sha2::{Digest as _, Sha256};
        let text = value.to_string();
        let hex: String = Sha256::digest(text.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        (text, format!("sha256:{hex}"))
    }

    /// An image of `layers` for the registry to serve, and its digest.
    async fn serve(server: &wiremock::MockServer, repository: &str, layers: &[&str]) -> String {
        use wiremock::matchers::{header, path};
        use wiremock::{Mock, ResponseTemplate};
        let digests: Vec<String> = layers
            .iter()
            .map(|l| document(&serde_json::json!(l)).1)
            .collect();
        let (config, config_digest) = document(&serde_json::json!({
            "architecture": "arm64", "os": "linux",
            "config": { "Entrypoint": ["/agent", "--goal", "write the release notes"] },
            "rootfs": { "type": "layers", "diff_ids": digests },
        }));
        let descriptors: Vec<_> = digests
            .iter()
            .map(|d| serde_json::json!({ "mediaType": "application/vnd.oci.image.layer.v1.tar+gzip", "digest": d, "size": 1 }))
            .collect();
        let (manifest, digest) = document(&serde_json::json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "config": { "mediaType": "application/vnd.oci.image.config.v1+json", "digest": config_digest, "size": config.len() },
            "layers": descriptors,
        }));
        for (at, body) in [
            (format!("/v2/{repository}/manifests/{digest}"), manifest),
            (format!("/v2/{repository}/blobs/{config_digest}"), config),
        ] {
            Mock::given(path(at))
                .and(header("authorization", "Bearer given-for-the-pair"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_raw(body, "application/vnd.oci.image.manifest.v1+json"),
                )
                .mount(server)
                .await;
        }
        digest
    }

    /// The record `built`, with `wrapped` placed as an agent made from
    /// `original` when given.
    fn record(placed: Option<(&str, &str)>) -> tenir_record::Snapshot {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/trees/built");
        let mut platform =
            std::fs::read_to_string(root.join("platform/lab/platform.yaml")).unwrap();
        if let Some((wrapped, original)) = placed {
            platform.push_str(&format!(
                "workloads:\n  - workload: growth/release-notes\n    image: {wrapped}\n    original: {original}\n    command: [/agent, --goal, write the release notes]\n    finishWithin: 10m\n    allocation: {{ cpu: \"1\", memory: 2Gi, atOnce: 1 }}\n    reach: {{}}\n"
            ));
        }
        let charter = std::fs::read(root.join("charter/lab.yaml")).unwrap();
        let files = std::collections::BTreeMap::from([
            (
                "platform/lab/platform.yaml".to_owned(),
                platform.into_bytes(),
            ),
            ("charter/lab.yaml".to_owned(), charter),
        ]);
        tenir_record::Snapshot::from_files(files).0
    }

    /// What the keeper's judgement says of a placement of `wrapped`, with
    /// the keeper's `args`, the registry reached at `server`.
    async fn judged(
        server: &wiremock::MockServer,
        args: &[&str],
        placed: (String, String),
        runner: &str,
    ) -> Vec<String> {
        use clap::Parser as _;
        let endpoint = format!("ghcr.io={}", server.uri());
        let mut all = vec!["keeper", "--registry-endpoint", endpoint.as_str()];
        all.extend(args);
        let parsed = Parsed::try_parse_from(all).expect("the arguments");
        let pack = std::fs::read_to_string(
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packs/ax/pack.yaml"),
        )
        .unwrap();
        let pack: String = pack
            .lines()
            .map(|line| match line.split_once("runnerLayer: ") {
                Some((before, image)) => {
                    let (name, _) = image.split_once("@sha256:").unwrap();
                    format!("{before}runnerLayer: {name}@{runner}\n")
                }
                None => format!("{line}\n"),
            })
            .collect();
        tokio::task::spawn_blocking(move || {
            let packs = tenir_packs::Index::builtin_with([("ax/pack.yaml".to_owned(), pack)])
                .expect("packs");
            super::super::verify::wraps_with(
                &record(None),
                &record(Some((&placed.0, &placed.1))),
                &packs,
                &registry_read(&parsed.keeper),
                &parsed.keeper.registry_endpoint,
            )
            .into_iter()
            .map(|e| format!("{}: {}", e.field, e.message))
            .collect()
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn a_placement_s_wrap_is_judged_with_the_registry_s_secret() {
        // rustls 0.23.48 deprecates ring for its lack of post-quantum key exchange; Tenir keeps ring.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let dir = tempfile::TempDir::new().unwrap();
        let server = registry().await;
        let secret = config(&dir, "read.json", "ghcr.io", PAIR);
        let repository = "acme/agents/release-notes-agent";
        let original = serve(&server, "acme/release-notes-agent", &["app"]).await;
        let original = format!("ghcr.io/acme/release-notes-agent@{original}");
        let runner = serve(&server, "acme/agents/ax-runner-layer", &["runner"]).await;
        let right = serve(&server, repository, &["app", "runner"]).await;
        let wrong = serve(&server, repository, &["app", "other"]).await;
        let without = serve(&server, repository, &["app"]).await;
        let missing = format!("sha256:{}", "0".repeat(64));
        let placed = |digest: &str| {
            (
                format!("ghcr.io/{repository}:wrap-1@{digest}"),
                original.clone(),
            )
        };
        let with_secret = ["--registry-auth", secret.as_str()];

        let said = judged(&server, &with_secret, placed(&right), &runner).await;
        assert!(said.is_empty(), "{said:#?}");
        for (digest, why) in [
            (&wrong, "layer 2 is sha256:"),
            (
                &without,
                "it has 1 layer, where the original plus the runner layer has 2 layers",
            ),
            (&missing, "cannot be checked, so it does not pass"),
        ] {
            let said = judged(&server, &with_secret, placed(digest), &runner).await;
            assert_eq!(said.len(), 1, "{said:#?}");
            let image = placed(digest).0;
            assert!(
                said[0].starts_with(&format!("workloads[0].image: {image} ")),
                "{said:#?}"
            );
            assert!(said[0].contains(why), "{said:#?}");
        }

        // Without the Secret, or with one for another registry, the same
        // right wrap does not pass, and the reason says what was missing.
        let elsewhere = config(&dir, "elsewhere.json", "quay.io", PAIR);
        let said = judged(
            &server,
            &["--registry-auth", &elsewhere],
            placed(&right),
            &runner,
        )
        .await;
        assert_eq!(said.len(), 1, "{said:#?}");
        assert!(
            said[0].contains(&format!("no sign-in for ghcr.io was found in {elsewhere}")),
            "{said:#?}"
        );
        assert!(!said[0].contains(PAIR), "{said:#?}");
    }

    #[test]
    fn reads_owner_and_name_from_the_url() {
        assert_eq!(
            repository("https://github.com/acme/record.git").unwrap(),
            ("acme".to_owned(), "record".to_owned())
        );
        assert!(repository("https://gitlab.com/a/b.git").is_err());
        assert!(repository("https://github.com/a").is_err());
    }
}
