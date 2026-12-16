// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The suite's cluster. Every command names the suite's own kubeconfig and
//! context, which `suite/cluster/up.sh` wrote, and never the user's.

use std::future::Future;
use std::io::{BufRead, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use tenir_cluster::Reader;

pub struct Cluster {
    pub work: PathBuf,
    pub kubeconfig: PathBuf,
    pub context: String,
}

impl Cluster {
    pub fn from_env() -> anyhow::Result<Self> {
        let work = PathBuf::from(
            std::env::var("TENIR_SUITE_WORK")
                .context("TENIR_SUITE_WORK is not set: run the suite through suite/run.sh")?,
        );
        let kubeconfig = work.join("kubeconfig");
        if !kubeconfig.exists() {
            bail!(
                "{} does not exist: run suite/cluster/up.sh",
                kubeconfig.display()
            );
        }
        let context =
            std::env::var("TENIR_SUITE_CONTEXT").unwrap_or_else(|_| "kind-tenir-suite".into());
        Ok(Self {
            work,
            kubeconfig,
            context,
        })
    }

    fn command(&self) -> Command {
        let mut command = Command::new("kubectl");
        command
            .arg("--kubeconfig")
            .arg(&self.kubeconfig)
            .arg("--context")
            .arg(&self.context);
        command
    }

    /// Runs kubectl and returns what it printed.
    pub fn kubectl(&self, args: &[&str]) -> anyhow::Result<String> {
        self.kubectl_with(args, None)
    }

    pub fn kubectl_with(&self, args: &[&str], input: Option<&[u8]>) -> anyhow::Result<String> {
        let mut command = self.command();
        command
            .args(args)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command
            .spawn()
            .with_context(|| format!("kubectl {}", args.join(" ")))?;
        if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
            stdin.write_all(input)?;
        }
        let out = child.wait_with_output()?;
        if !out.status.success() {
            bail!(
                "kubectl {}: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// Runs kubectl as [`Cluster::kubectl`] does, and stops it once `limit`
    /// has passed: an exec that hangs ends as an error that says so, and
    /// holds nothing up past it.
    pub fn kubectl_within(&self, args: &[&str], limit: Duration) -> anyhow::Result<String> {
        let mut child = self
            .command()
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("kubectl {}", args.join(" ")))?;
        let read = |pipe: Option<Box<dyn std::io::Read + Send>>| {
            std::thread::spawn(move || {
                let mut out = Vec::new();
                if let Some(mut pipe) = pipe {
                    let _ = pipe.read_to_end(&mut out);
                }
                out
            })
        };
        let stdout = read(
            child
                .stdout
                .take()
                .map(|p| Box::new(p) as Box<dyn std::io::Read + Send>),
        );
        let stderr = read(
            child
                .stderr
                .take()
                .map(|p| Box::new(p) as Box<dyn std::io::Read + Send>),
        );
        let began = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if began.elapsed() > limit {
                let _ = child.kill();
                let _ = child.wait();
                bail!(
                    "kubectl {}: no end within {} s, stopped",
                    args.join(" "),
                    limit.as_secs()
                );
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        let out = stdout.join().unwrap_or_default();
        let err = stderr.join().unwrap_or_default();
        if !status.success() {
            bail!(
                "kubectl {}: {}",
                args.join(" "),
                String::from_utf8_lossy(&err).trim()
            );
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    /// Applies a file server-side, as the rebuild notes do.
    pub fn apply(&self, file: &Path) -> anyhow::Result<()> {
        let path = file.display().to_string();
        self.kubectl(&["apply", "--server-side", "--force-conflicts", "-f", &path])?;
        Ok(())
    }

    /// A reader with the suite's own rights, the cluster admin's: for its
    /// plumbing, its setup and its checks.
    pub async fn reader(&self) -> anyhow::Result<Reader> {
        Ok(Reader::from_kubeconfig(&self.kubeconfig, Some(&self.context)).await?)
    }

    /// A reader for the keeper's code, acting as the keeper's own account,
    /// `system:serviceaccount:tenir-system:tenir-keeper`: what its Role
    /// does not grant, the keeper does not get.
    pub async fn keeper_reader(&self) -> anyhow::Result<Reader> {
        Ok(Reader::from_kubeconfig_as(
            &self.kubeconfig,
            Some(&self.context),
            Some(&tenir_cluster::ActAs::keeper()),
        )
        .await?)
    }

    /// A writer for the keeper's code, acting as the keeper's own account.
    pub async fn keeper_writer(
        &self,
        scope: tenir_cluster::Scope,
    ) -> anyhow::Result<tenir_cluster::Writer> {
        Ok(tenir_cluster::Writer::from_kubeconfig_as(
            &self.kubeconfig,
            Some(&self.context),
            scope,
            Some(&tenir_cluster::ActAs::keeper()),
        )
        .await?)
    }

    /// Forwards a free local port to a port of a Service or pod, for as long
    /// as the forward lives. A forward enters the pod itself, so network
    /// policies do not stand in its way.
    pub fn port_forward(
        &self,
        namespace: &str,
        target: &str,
        port: u16,
    ) -> anyhow::Result<PortForward> {
        let mut child = self
            .command()
            .args(["-n", namespace, "port-forward", target, &format!(":{port}")])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("kubectl port-forward")?;
        let first_stderr = child.stderr.take();
        let mut lines = BufReader::new(child.stdout.take().expect("piped")).lines();
        let local = loop {
            let Some(line) = lines.next() else {
                let _ = child.kill();
                bail!("kubectl port-forward {namespace}/{target} stopped before it forwarded");
            };
            let line = line?;
            if let Some(rest) = line.strip_prefix("Forwarding from 127.0.0.1:")
                && let Some((local, _)) = rest.split_once(' ')
            {
                break local.parse::<u16>().context("the forwarded port")?;
            }
        };
        std::thread::spawn(move || lines.for_each(drop));
        let current = Arc::new(Mutex::new(Some(child)));
        if let Some(stderr) = first_stderr {
            lost_when(stderr, current.clone());
        }
        let stop = Arc::new(AtomicBool::new(false));
        // A port-forward follows one pod. When that pod is replaced, as an
        // upgrade replaces AX's server, it starts again on the same port.
        let (kubeconfig, context) = (self.kubeconfig.clone(), self.context.clone());
        let (namespace, target) = (namespace.to_owned(), target.to_owned());
        let (watched, stopped) = (current.clone(), stop.clone());
        std::thread::spawn(move || {
            while !stopped.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_secs(1));
                let mut held = watched.lock().expect("the port-forward");
                let exited = held
                    .as_mut()
                    .is_none_or(|c| c.try_wait().ok().flatten().is_some());
                if exited && !stopped.load(Ordering::SeqCst) {
                    *held = Command::new("kubectl")
                        .arg("--kubeconfig")
                        .arg(&kubeconfig)
                        .arg("--context")
                        .arg(&context)
                        .args([
                            "-n",
                            &namespace,
                            "port-forward",
                            &target,
                            &format!("{local}:{port}"),
                        ])
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::piped())
                        .spawn()
                        .ok();
                    if let Some(stderr) = held.as_mut().and_then(|c| c.stderr.take()) {
                        lost_when(stderr, watched.clone());
                    }
                }
            }
        });
        Ok(PortForward {
            current,
            stop,
            port: local,
        })
    }
}

/// Ends the port-forward when kubectl says it lost its pod, which it says
/// without exiting, so that it starts again on the new one.
fn lost_when(stderr: std::process::ChildStderr, current: Arc<Mutex<Option<Child>>>) {
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            let lost = [
                "lost connection to pod",
                "error forwarding port",
                "not found",
                "unable to",
            ]
            .iter()
            .any(|sign| line.contains(sign));
            if lost {
                if let Some(child) = current.lock().expect("the port-forward").as_mut() {
                    let _ = child.kill();
                }
                return;
            }
        }
    });
}

pub struct PortForward {
    current: Arc<Mutex<Option<Child>>>,
    stop: Arc<AtomicBool>,
    pub port: u16,
}

impl Drop for PortForward {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(mut child) = self.current.lock().expect("the port-forward").take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Looks every five seconds until `look` gives a value, or fails after
/// `timeout` with the last thing it saw.
pub async fn wait_until<T, F, Fut>(what: &str, timeout: Duration, mut look: F) -> anyhow::Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = anyhow::Result<Result<T, String>>>,
{
    let started = Instant::now();
    loop {
        match look().await? {
            Ok(value) => {
                println!("  {what}: after {}s", started.elapsed().as_secs());
                return Ok(value);
            }
            Err(seen) if started.elapsed() > timeout => {
                bail!("{what}: not within {}s; last: {seen}", timeout.as_secs())
            }
            Err(_) => tokio::time::sleep(Duration::from_secs(5)).await,
        }
    }
}
