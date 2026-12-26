// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the scenarios about tasks share: first-task's record with Tenir
//! installed, the model stand-in and its credential, the sample images, and
//! the keeper as it runs in the cluster, with its trials, its scenario runs,
//! its run checks and its endpoints for the CLI.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, bail, ensure};
use tempfile::TempDir;
use tenir_cluster::{Reader, Scope, Writer};
use tenir_githost::GitHost;
use tenir_keeper::ax_sync::AxAt;
use tenir_keeper::checks::run::ClusterRunChecks;
use tenir_keeper::checks::scenario::ClusterScenarios;
use tenir_keeper::r#loop::serve;
use tenir_keeper::run::PoolLogs;
use tenir_keeper::runs::ClusterRuns;
use tenir_keeper::state::{Report, Shared, WorkloadState, WorkloadView};
use tenir_keeper::trial::{ClusterTrials, TrialSettings};
use tenir_keeper::{Status, draft};

use super::{NOT_BUILT, common};
use crate::cluster::{Cluster, PortForward};
use crate::keeper::{drive, tick_once};

/// The model credential's value in the suite: a plainly fake key, which the
/// stand-in expects.
pub const DUMMY_KEY: &str = "sk-dummy-tenir";
pub const STANDIN_HOST: &str = "model-standin.tenir-standin.svc";

pub fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

pub fn run(program: &str, args: &[&str]) -> anyhow::Result<String> {
    let out = Command::new(program)
        .args(args)
        .output()
        .with_context(|| format!("{program} {}", args.join(" ")))?;
    if !out.status.success() {
        bail!(
            "{program} {}: {}{}",
            args.join(" "),
            String::from_utf8_lossy(&out.stdout).trim(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// `tenir` as the suite built it.
pub fn tenir(args: &[&str]) -> anyhow::Result<String> {
    let binary = std::env::var("TENIR_SUITE_TENIR").context("TENIR_SUITE_TENIR is not set")?;
    run(&binary, args)
}

/// The tag the suite pushes its sample images under.
pub const SAMPLE_TAG: &str = "suite";

/// Builds an image from a directory, pushes it to the kind registry under
/// [`SAMPLE_TAG`] and gives it pinned by digest.
pub fn image(name: &str, dir: &Path, build_args: &[String]) -> anyhow::Result<String> {
    let registry = crate::images::registry();
    let tag = format!("{registry}/tenir/samples/{name}:{SAMPLE_TAG}");
    let mut args = vec!["build", "--quiet", "-t", &tag];
    for arg in build_args {
        args.push("--build-arg");
        args.push(arg);
    }
    let dir = dir.display().to_string();
    args.push(&dir);
    run("docker", &args)?;
    run("docker", &["push", "--quiet", &tag])?;
    let digest = run("crane", &["digest", &tag])?;
    Ok(format!("{registry}/tenir/samples/{name}@{digest}"))
}

/// An image made from another with a Dockerfile's further lines.
pub fn image_from(name: &str, base: &str, lines: &str) -> anyhow::Result<String> {
    let dir = TempDir::new()?;
    std::fs::write(
        dir.path().join("Dockerfile"),
        format!("FROM {base}\n{lines}\n"),
    )?;
    image(name, dir.path(), &[])
}

/// The sample service, the shop, whose answers name this version.
pub fn shop(version: &str) -> anyhow::Result<String> {
    image(
        "shop",
        &root().join("fixtures/services/shop"),
        &[format!("VERSION={version}")],
    )
}

/// The echo sample.
pub fn echo() -> anyhow::Result<String> {
    image("echo", &root().join("fixtures/agents/echo"), &[])
}

const APPLY: [&str; 5] = ["apply", "--server-side", "--force-conflicts", "-f", "-"];

/// The stand-in in the cluster, with the key it expects. Its certificate
/// comes from Agent Substrate's signer, which does not exist until the
/// build, so this does not wait for the pod.
fn run_standin(cluster: &Cluster, standin: &str) -> anyhow::Result<()> {
    let manifest = std::fs::read_to_string(root().join("fixtures/model-standin/standin.yaml"))?
        .replace("__IMAGE__", standin);
    cluster.kubectl_with(&APPLY, Some(manifest.as_bytes()))?;
    let secret = format!(
        "apiVersion: v1\nkind: Secret\nmetadata: {{ name: model-standin, namespace: tenir-standin }}\nstringData: {{ token: {DUMMY_KEY} }}\n"
    );
    cluster.kubectl_with(&APPLY, Some(secret.as_bytes()))?;
    // The wrap Jobs push with this; the kind registry needs no sign-in.
    cluster.kubectl_with(
        &APPLY,
        Some(b"apiVersion: v1\nkind: Secret\nmetadata: { name: tenir-registry-push, namespace: tenir-system }\ntype: kubernetes.io/dockerconfigjson\nstringData: { .dockerconfigjson: '{\"auths\":{}}' }\n"),
    )?;
    Ok(())
}

/// Waits until the stand-in is serving. Call this once Agent Substrate's
/// signer is up: before that, the pod's certificate is never issued, and a
/// rollout that waited would miss its progress deadline and stay failed.
fn wait_standin(cluster: &Cluster) -> anyhow::Result<()> {
    cluster.kubectl(&[
        "-n",
        "tenir-standin",
        "rollout",
        "restart",
        "deployment/model-standin",
    ])?;
    let status = [
        "-n",
        "tenir-standin",
        "rollout",
        "status",
        "deployment/model-standin",
        "--timeout=10m",
    ];
    // A Deployment that missed its progress deadline while the node was
    // stopped says so until it next progresses.
    if cluster.kubectl(&status).is_err() {
        std::thread::sleep(std::time::Duration::from_secs(10));
        cluster.kubectl(&status)?;
    }
    Ok(())
}

/// The model credential's Secret in growth's runs namespace, which ops
/// create once Tenir has made the namespace: it goes with the namespace,
/// which follows the record.
async fn credential(cluster: &Cluster) -> anyhow::Result<()> {
    crate::cluster::wait_until(
        "growth's runs namespace",
        Duration::from_secs(600),
        || async {
            let found = cluster.kubectl(&[
                "get",
                "namespace",
                "tenir-runs-growth",
                "--ignore-not-found",
                "-o",
                "name",
            ])?;
            Ok(if found.trim().is_empty() {
                Err("not there yet".to_owned())
            } else {
                Ok(())
            })
        },
    )
    .await?;
    let secret = format!(
        "apiVersion: v1\nkind: Secret\nmetadata:\n  name: growth-openai\n  namespace: tenir-runs-growth\n  labels: {{ ax.io/credential: \"true\" }}\nstringData: {{ token: {DUMMY_KEY} }}\n"
    );
    cluster.kubectl_with(&APPLY, Some(secret.as_bytes()))?;
    Ok(())
}

/// Makes the egress gateway trust the service-DNS CA that signs the
/// stand-in's certificate, with Agent Substrate's own test setup at the
/// release the pack pins, as AX's tests do for their echo server. Outside
/// tests the gateway trusts the public roots only.
fn trust_local_origins(cluster: &Cluster) -> anyhow::Result<()> {
    let pack = std::fs::read_to_string(root().join("packs/agent-substrate/pack.yaml"))?;
    let release = pack
        .lines()
        .find_map(|l| l.strip_prefix("  release: "))
        .context("the agent-substrate pack names no release")?
        .trim();
    let clone = cluster.work.join(format!("substrate-{release}"));
    let out = Command::new("hack/setup-e2e-egress-tls-kind.sh")
        .current_dir(&clone)
        .env("KUBECONFIG", &cluster.kubeconfig)
        .env("KUBECTL_CONTEXT", &cluster.context)
        .output()
        .with_context(|| format!("{}/hack/setup-e2e-egress-tls-kind.sh", clone.display()))?;
    ensure!(
        out.status.success(),
        "setup-e2e-egress-tls-kind.sh: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(())
}

/// The keeper's endpoints for the CLI, on a free local port.
pub async fn endpoints(shared: Shared, runs: ClusterRuns) -> anyhow::Result<String> {
    let port = std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port();
    let address = format!("127.0.0.1:{port}");
    tokio::spawn(serve(
        address.parse()?,
        shared,
        Some(Arc::new(runs)),
        std::future::pending(),
    ));
    for _ in 0..50 {
        if tokio::net::TcpStream::connect(&address).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(format!("http://{address}"))
}

/// Whether each of the workloads is kept.
pub fn kept(views: &[WorkloadView], workloads: &[&str]) -> bool {
    workloads.iter().all(|w| {
        views
            .iter()
            .any(|v| v.workload == *w && v.state == WorkloadState::Kept)
    })
}

pub struct Setup<'c> {
    pub cluster: &'c Cluster,
    pub reader: &'static Reader,
    pub keeper: common::SuiteKeeper<'static, 'c>,
    pub bare: PathBuf,
    pub dir: TempDir,
    pub shared: Shared,
    /// The keeper's endpoints, for `--keeper`.
    pub url: String,
    /// AX through a port-forward, once the build has made it.
    pub ax: Option<PortForward>,
    pub runs: ClusterRuns,
    /// How the keeper's trials and wraps run, kept to change them.
    pub trial: TrialSettings,
    pub writer: Writer,
}

impl<'c> Setup<'c> {
    /// first-task's record with Tenir installed, the stand-in and the model
    /// credential, and the keeper as it runs in the cluster, which tries
    /// declarations and serves the CLI. These scenarios do not prove the
    /// build, so Argo CD keeps the images it runs: the build does not
    /// restart it.
    pub async fn start(cluster: &'c Cluster) -> anyhow::Result<Self> {
        let (record, inputs) = common::prepare_from(
            cluster,
            common::first_task_files()?,
            true,
            common::ArgoImages::Running,
        )
        .context(NOT_BUILT)?;
        // The keeper borrows the reader for as long as the scenario runs.
        // The keeper's code acts as the keeper's own account.
        let reader: &'static Reader = Box::leak(Box::new(cluster.keeper_reader().await?));
        let tenir_image = inputs.keeper_image.clone();
        let (mut keeper, bare, dir) = common::keeper(cluster, reader, record, inputs)?;
        let standin = image("model-standin", &root().join("fixtures/model-standin"), &[])?;
        run_standin(cluster, &standin)?;
        let writer = cluster.keeper_writer(Scope::tenir()).await?;
        let mut settings = TrialSettings::new(tenir_image, "http://ax-server.ax-system.svc:8080");
        // The keeper runs on this machine and reads the registry at
        // localhost:5001, or the port the run names; its Jobs reach it as
        // kind-registry.
        let in_cluster = crate::images::cluster_registry()?;
        // The keeper, on this machine, reads the registry that the charter
        // names under its address on the cluster's network at this
        // machine's name for it.
        settings.endpoints = vec![
            crate::images::host_endpoint()?
                .parse()
                .map_err(|e| anyhow::anyhow!("{e}"))?,
        ];
        settings.job_endpoints = vec![
            format!("{}=http://kind-registry:5000", crate::images::registry())
                .parse()
                .map_err(|e| anyhow::anyhow!("{e}"))?,
            format!("{in_cluster}=http://{in_cluster}")
                .parse()
                .map_err(|e| anyhow::anyhow!("{e}"))?,
        ];
        if let Some(engine) = crate::standin::engine() {
            keeper.engine = engine;
        }
        keeper.trials = Some(Arc::new(ClusterTrials {
            reader: reader.clone(),
            writer: writer.clone(),
            settings: settings.clone(),
        }));
        let runs = ClusterRuns {
            reader: reader.clone(),
            writer: writer.clone(),
        };
        let shared = Shared::new("lab");
        let url = endpoints(shared.clone(), runs.clone()).await?;
        Ok(Self {
            cluster,
            reader,
            keeper,
            bare,
            dir,
            shared,
            url,
            ax: None,
            runs,
            trial: settings,
            writer,
        })
    }

    /// The wraps append `runner` from now on, or this release's runner
    /// layer without one.
    pub fn wrap_with(&mut self, runner: Option<tenir_record::values::ImageRef>) {
        self.trial.runner_layer = runner;
        self.keeper.trials = Some(Arc::new(ClusterTrials {
            reader: self.reader.clone(),
            writer: self.writer.clone(),
            settings: self.trial.clone(),
        }));
    }

    /// The record's directory, for `--local`.
    pub fn local(&self) -> String {
        self.dir.path().display().to_string()
    }

    /// One tick, with what it saw kept for the keeper's endpoints.
    pub async fn tick(&self) -> anyhow::Result<Status> {
        let (status, pause) = tick_once(&self.keeper, self.cluster, "avery").await?;
        self.shared.record(status.clone()).await;
        if let Some(views) = self.keeper.last_views() {
            self.shared.record_views(views).await;
        }
        if let Some(record) = self.keeper.last_record() {
            self.shared.record_snapshot(record).await;
        }
        if pause {
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
        Ok(status)
    }

    /// `tenir declare` of an image as growth's, in alice's name.
    pub fn declare(&self, name: &str, image: &str) -> anyhow::Result<()> {
        println!(
            "  {}",
            tenir(&[
                "declare",
                image,
                "--team",
                "growth",
                "--name",
                name,
                "--local",
                &self.local(),
                "--as",
                "alice",
            ])?
        );
        Ok(())
    }

    /// The cards Tenir posts on the open declarations, once there are `n`.
    pub async fn cards(&self, n: usize) -> anyhow::Result<Vec<(String, String)>> {
        let started = Instant::now();
        loop {
            self.tick().await?;
            let mut cards = Vec::new();
            for change in self.keeper.host.all_open_changes().await? {
                let comments = self.keeper.host.comments(&change.change).await?;
                if let Some(card) = comments.iter().find(|c| c.body.contains(draft::DRAFTED)) {
                    cards.push((change.title.clone(), card.body.clone()));
                }
            }
            if cards.len() == n {
                return Ok(cards);
            }
            ensure!(
                started.elapsed() < Duration::from_secs(1200),
                "the drafts did not come within 20 minutes"
            );
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    }

    /// `tenir accept`, in alice's name.
    pub fn accept(&self, name: &str) -> anyhow::Result<()> {
        println!(
            "  {}",
            tenir(&[
                "accept",
                &format!("growth/{name}"),
                "--local",
                &self.local(),
                "--as",
                "alice"
            ])?
        );
        Ok(())
    }

    /// Builds the platform and places what was accepted; ops approve what
    /// goes to them. Then the keeper reaches AX, runs scenarios and checks
    /// runs. Gives how many pull requests that took.
    pub async fn build(&mut self) -> anyhow::Result<usize> {
        let opened = drive(
            &self.keeper,
            self.cluster,
            "avery",
            Duration::from_secs(3600),
        )
        .await
        .context(NOT_BUILT)?;
        wait_standin(self.cluster)?;
        println!("  the stand-in runs at https://{STANDIN_HOST}");
        credential(self.cluster).await?;
        println!("  ops made growth's model credential in tenir-runs-growth");
        trust_local_origins(self.cluster)?;
        println!("  the egress gateway trusts the stand-in's certificate");
        self.connect_ax()?;
        Ok(opened.len())
    }

    /// The keeper reaches AX's server through a port-forward, and runs
    /// scenarios and syncs AX's objects there. A forward stays with the pod
    /// it started on, so after AX's server moves the keeper connects again.
    pub fn connect_ax(&mut self) -> anyhow::Result<()> {
        let ax = self
            .cluster
            .port_forward("ax-system", "svc/ax-server", 8080)?;
        let ax_url = format!("http://127.0.0.1:{}", ax.port);
        let exit = self
            .keeper
            .packs
            .get("ax")
            .and_then(|p| p.exit_record.clone())
            .context("the AX pack's exit record")?;
        self.keeper.scenarios = Some(Arc::new(ClusterScenarios {
            ax: ax_url.clone(),
            logs: PoolLogs {
                client: self.reader.read_only_client(),
                namespace: "tenir-workers".into(),
                pool: "tenir-workers".into(),
            },
            exit,
            router: None,
            now: jiff::Timestamp::now,
        }));
        self.keeper.ax = Some(Arc::new(AxAt(ax_url)));
        self.ax = Some(ax);
        Ok(())
    }

    /// The keeper also checks the runs and repairs what it may.
    pub fn check_runs(&mut self) {
        self.keeper.run_checks = Some(Arc::new(ClusterRunChecks {
            reader: self.reader.clone(),
            substrate_namespace: "ate-system".into(),
        }));
        self.keeper.runs = Some(Arc::new(self.runs.clone()));
    }

    /// The keeper lists runs, and so sweeps the tasks killed runs leave, but
    /// judges no run and so repairs none.
    pub fn sweep_only(&mut self) {
        self.keeper.runs = Some(Arc::new(self.runs.clone()));
    }

    /// AX's address through the port-forward.
    pub fn ax_url(&self) -> anyhow::Result<String> {
        let ax = self
            .ax
            .as_ref()
            .context("AX is reached once the build has made it")?;
        Ok(format!("http://127.0.0.1:{}", ax.port))
    }

    /// Ticks until `done` holds for what the keeper reports, printing each
    /// new status.
    pub async fn until(
        &self,
        what: &str,
        limit: Duration,
        mut done: impl FnMut(&Report) -> anyhow::Result<bool>,
    ) -> anyhow::Result<()> {
        let started = Instant::now();
        let mut last = String::new();
        loop {
            let status = self.tick().await?;
            let shown = format!("{status:?}");
            if shown != last {
                println!("  {shown}");
                last = shown;
            }
            let report = self.shared.report().await;
            if done(&report)? {
                return Ok(());
            }
            ensure!(
                started.elapsed() < limit,
                "{what} did not happen within {} minutes; last: {last}",
                limit.as_secs() / 60
            );
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    }

    /// The record at the head of main.
    pub fn head(&self) -> anyhow::Result<tenir_record::Snapshot> {
        common::head_record(&self.bare)
    }

    /// Declares, tries and accepts the images, as growth's, and builds the
    /// platform that places them.
    pub async fn accepted(&mut self, images: &[(&str, &str)]) -> anyhow::Result<()> {
        for (name, image) in images {
            self.declare(name, image)?;
        }
        self.cards(images.len()).await?;
        for (name, _) in images {
            self.accept(name)?;
        }
        let opened = self.build().await?;
        println!("  the build and the placements: {opened} pull requests");
        Ok(())
    }

    /// A change of alice's to a file of the record, merged once the gate
    /// passes; ops approve what waits for them.
    pub async fn as_alice(&self, branch: &str, path: &str, text: String) -> anyhow::Result<()> {
        self.as_person("alice", branch, path, text).await
    }

    /// A change of `login`'s to a file of the record, merged once the gate
    /// passes; ops approve what waits for them.
    pub async fn as_person(
        &self,
        login: &str,
        branch: &str,
        path: &str,
        text: String,
    ) -> anyhow::Result<()> {
        let host = &self.keeper.host;
        let change = host.open_change_as(
            tenir_githost::NewChange {
                branch: branch.into(),
                title: branch.into(),
                body: String::new(),
                files: [(path.to_owned(), Some(text.into_bytes()))].into(),
            },
            login,
        )?;
        if host.change(&change).await?.gate == tenir_githost::Gate::Pending {
            host.approve(&change, "avery")?;
        }
        let gate = host.change(&change).await?.gate;
        ensure!(gate == tenir_githost::Gate::Passed, "{branch}: {gate:?}");
        host.merge(&change).await?;
        crate::record::publish(&self.bare, self.cluster)?;
        println!("  {login}'s {branch} merged as #{}", change.number);
        Ok(())
    }

    /// Ticks until the keeper has nothing under way. The local Git host
    /// judges a change against main as it is at that moment, so a person's
    /// change merged beside one of Tenir's would leave Tenir's behind.
    pub async fn until_idle(&self) -> anyhow::Result<()> {
        let started = Instant::now();
        loop {
            let status = self.tick().await?;
            if matches!(status, Status::Idle { .. }) {
                return Ok(());
            }
            ensure!(
                started.elapsed() < Duration::from_secs(15 * 60),
                "the keeper still had something under way after 15 minutes: {status:?}"
            );
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    }

    /// Ticks until the workload's CronJob is on the cluster.
    pub async fn placed(&self, name: &str) -> anyhow::Result<()> {
        let cluster = self.cluster;
        self.until(
            &format!("growth/{name}'s CronJob"),
            Duration::from_secs(1200),
            |_| {
                Ok(!cluster
                    .kubectl(&[
                        "-n",
                        "tenir-runs-growth",
                        "get",
                        "cronjob",
                        name,
                        "--ignore-not-found",
                        "-o",
                        "name",
                    ])?
                    .trim()
                    .is_empty())
            },
        )
        .await
    }

    /// A run on demand, and its result once it has finished.
    pub async fn run_once(&self, name: &str) -> anyhow::Result<serde_json::Value> {
        let workload = format!("growth/{name}");
        let before: Vec<String> = self
            .runs_of(&workload)?
            .iter()
            .filter_map(|r| r["job"].as_str().map(str::to_owned))
            .collect();
        println!("  {}", tenir(&["run", &workload, "--keeper", &self.url])?);
        let started = Instant::now();
        loop {
            self.tick().await?;
            if let Some(run) = self.runs_of(&workload)?.into_iter().find(|r| {
                r["job"]
                    .as_str()
                    .is_some_and(|j| !before.iter().any(|b| b == j))
                    && r["state"] != "running"
                    && !r["result"].is_null()
            }) {
                return Ok(run);
            }
            ensure!(
                started.elapsed() < Duration::from_secs(900),
                "{workload}'s run on demand did not finish"
            );
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    }

    /// `tenir runs` of a workload.
    pub fn runs_of(&self, workload: &str) -> anyhow::Result<Vec<serde_json::Value>> {
        let runs: serde_json::Value = serde_json::from_str(&tenir(&[
            "runs", workload, "--keeper", &self.url, "--json",
        ])?)?;
        Ok(runs["runs"].as_array().cloned().unwrap_or_default())
    }

    /// The open decisions whose cause starts with `cause`.
    pub fn open_decisions(
        &self,
        cause: &str,
    ) -> anyhow::Result<Vec<tenir_record::decision::Decision>> {
        Ok(self
            .head()?
            .decisions
            .into_values()
            .filter(|d| d.cause.starts_with(cause) && d.is_open())
            .collect())
    }

    /// Declares, tries, accepts and keeps the images, as growth's.
    pub async fn kept(&mut self, images: &[(&str, &str)]) -> anyhow::Result<()> {
        self.accepted(images).await?;
        let names: Vec<String> = images.iter().map(|(n, _)| format!("growth/{n}")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        self.until("keeping them", Duration::from_secs(2400), |report| {
            Ok(kept(&report.workloads, &names))
        })
        .await
    }
}
