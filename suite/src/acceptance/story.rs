// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the cluster has to say for itself, kept while it happens. Kubernetes
//! forgets an event within the hour, and the keeper takes a failed build
//! away with the Job whose log says why: a story written at the end would
//! miss both.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::Value;

use crate::cluster::Cluster;

/// What the machine used while the group ran.
#[derive(Default)]
pub struct Used {
    pub peak_memory: Option<f64>,
    pub busy_cpus: Option<f64>,
}

/// Keeps every event of the cluster in `events.txt`, and the log of every
/// container that ended badly under `pods/`, until it is stopped.
pub struct Recorder {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<Used>,
}

impl Recorder {
    pub fn start(cluster: Option<&Cluster>, dir: &Path) -> anyhow::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let cluster = cluster.map(|c| Cluster {
            work: c.work.clone(),
            kubeconfig: c.kubeconfig.clone(),
            context: c.context.clone(),
        });
        if cluster.is_some() {
            std::fs::create_dir_all(dir.join("pods"))?;
        }
        let dir = dir.to_owned();
        let thread = std::thread::spawn(move || record(cluster.as_ref(), &dir, &stopped));
        Ok(Self { stop, thread })
    }

    pub fn stop(self) -> Used {
        self.stop.store(true, Ordering::SeqCst);
        self.thread.join().unwrap_or_default()
    }
}

fn record(cluster: Option<&Cluster>, dir: &Path, stop: &AtomicBool) -> Used {
    let mut events: Option<Child> = None;
    let mut kept = BTreeSet::new();
    let mut peak: Option<f64> = None;
    let start = processor_time();
    let mut look = 0;
    while !stop.load(Ordering::SeqCst) {
        if let Some(used) = memory_in_use() {
            peak = Some(peak.map_or(used, |p| p.max(used)));
        }
        if let Some(cluster) = cluster
            && look % 5 == 0
        {
            // The watch ends when the API server goes away for a moment.
            let watching = events
                .as_mut()
                .is_some_and(|w| w.try_wait().is_ok_and(|ended| ended.is_none()));
            if !watching {
                events = watch_events(cluster, &dir.join("events.txt"));
            }
            keep_bad_ends(cluster, &dir.join("pods"), &mut kept);
        }
        look += 1;
        std::thread::sleep(Duration::from_secs(3));
    }
    if let Some(mut watch) = events {
        let _ = watch.kill();
        let _ = watch.wait();
    }
    Used {
        peak_memory: peak,
        busy_cpus: start.zip(processor_time()).and_then(|(from, to)| {
            let (busy, all) = (to.0 - from.0, to.1 - from.1);
            let cpus = std::thread::available_parallelism().ok()?.get() as f64;
            (all > 0.0).then(|| busy / all * cpus)
        }),
    }
}

/// The memory in use, in GiB, on Linux.
fn memory_in_use() -> Option<f64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let read = |name: &str| -> Option<f64> {
        let line = text.lines().find(|l| l.starts_with(name))?;
        line.split_whitespace().nth(1)?.parse().ok()
    };
    Some((read("MemTotal:")? - read("MemAvailable:")?) / 1_048_576.0)
}

/// The processors' time so far, busy and in all, on Linux.
fn processor_time() -> Option<(f64, f64)> {
    let text = std::fs::read_to_string("/proc/stat").ok()?;
    let times: Vec<f64> = text
        .lines()
        .next()?
        .split_whitespace()
        .skip(1)
        .take(8)
        .filter_map(|n| n.parse().ok())
        .collect();
    let all: f64 = times.iter().sum();
    let idle = times.get(3)? + times.get(4)?;
    Some((all - idle, all))
}

fn watch_events(cluster: &Cluster, file: &Path) -> Option<Child> {
    let file = std::fs::File::options()
        .create(true)
        .append(true)
        .open(file)
        .ok()?;
    Command::new("kubectl")
        .arg("--kubeconfig")
        .arg(&cluster.kubeconfig)
        .args(["--context", &cluster.context])
        .args(["get", "events", "--all-namespaces", "--watch", "--output"])
        .arg("custom-columns=LAST:.lastTimestamp,TYPE:.type,NAMESPACE:.metadata.namespace,KIND:.involvedObject.kind,NAME:.involvedObject.name,REASON:.reason,MESSAGE:.message")
        .stdin(Stdio::null())
        .stdout(file)
        .stderr(Stdio::null())
        .spawn()
        .ok()
}

/// A container that ended with an error, or cannot start.
struct BadEnd {
    namespace: String,
    pod: String,
    container: String,
    /// How often it was started again, which tells its ends apart.
    restarts: u64,
    /// The log is of the container before the one that runs now.
    previous: bool,
}

fn bad_ends(pods: &Value) -> Vec<BadEnd> {
    let mut found = Vec::new();
    for pod in pods["items"].as_array().into_iter().flatten() {
        let text = |field: &str| pod["metadata"][field].as_str().unwrap_or("?").to_owned();
        for status in ["initContainerStatuses", "containerStatuses"]
            .iter()
            .flat_map(|list| pod["status"][list].as_array().into_iter().flatten())
        {
            let failed = |state: &str| {
                status[state]["terminated"]["exitCode"]
                    .as_i64()
                    .is_some_and(|code| code != 0)
            };
            if failed("state") || failed("lastState") {
                found.push(BadEnd {
                    namespace: text("namespace"),
                    pod: text("name"),
                    container: status["name"].as_str().unwrap_or("?").to_owned(),
                    restarts: status["restartCount"].as_u64().unwrap_or(0),
                    previous: !failed("state"),
                });
            }
        }
    }
    found
}

fn keep_bad_ends(cluster: &Cluster, dir: &Path, kept: &mut BTreeSet<PathBuf>) {
    let Some(pods) = read(cluster, "pods") else {
        return;
    };
    for end in bad_ends(&pods) {
        let file = dir.join(format!(
            "{}.{}.{}.{}.log",
            end.namespace, end.pod, end.container, end.restarts
        ));
        // A cluster that goes round in circles fills no disk.
        if kept.len() >= 200 || kept.contains(&file) {
            continue;
        }
        let mut args = vec![
            "--namespace",
            &end.namespace,
            "logs",
            &end.pod,
            "--container",
            &end.container,
            "--tail=400",
            "--timestamps",
        ];
        if end.previous {
            args.push("--previous");
        }
        if let Ok(log) = cluster.kubectl_within(&args, Duration::from_secs(20))
            && std::fs::write(&file, log).is_ok()
        {
            kept.insert(file);
        }
    }
}

fn read(cluster: &Cluster, what: &str) -> Option<Value> {
    let out = cluster
        .kubectl_within(
            &["get", what, "--all-namespaces", "--output=json"],
            Duration::from_secs(30),
        )
        .ok()?;
    serde_json::from_str(&out).ok()
}

/// What stands wrong on the cluster now, as one clause: a pod with no room, a
/// Job that failed with the last thing it said, or a container that cannot
/// start.
pub fn cause(cluster: &Cluster) -> Option<String> {
    let pods = read(cluster, "pods")?;
    if let Some(why) = no_room(&pods) {
        return Some(why);
    }
    if let Some((namespace, job)) = failed_job(&read(cluster, "jobs")?) {
        let log = cluster
            .kubectl_within(
                &[
                    "--namespace",
                    &namespace,
                    "logs",
                    &format!("job/{job}"),
                    "--tail=1",
                ],
                Duration::from_secs(20),
            )
            .unwrap_or_default();
        let said = match log.trim() {
            "" => String::new(),
            last => format!(", and last said: {last}"),
        };
        return Some(format!("the Job {namespace}/{job} failed{said}"));
    }
    cannot_start(&pods)
}

/// A namespace where runs fail on purpose, as the scenarios have them do.
fn runs(object: &Value) -> bool {
    object["metadata"]["namespace"]
        .as_str()
        .is_some_and(|n| n.starts_with("tenir-runs-"))
}

fn named(object: &Value) -> String {
    let text = |field: &str| object["metadata"][field].as_str().unwrap_or("?");
    format!("{}/{}", text("namespace"), text("name"))
}

fn no_room(pods: &Value) -> Option<String> {
    for pod in pods["items"].as_array()? {
        for condition in pod["status"]["conditions"].as_array().into_iter().flatten() {
            if condition["type"] == "PodScheduled" && condition["reason"] == "Unschedulable" {
                let message = condition["message"].as_str().unwrap_or("no node takes it");
                let message = message.split(" preemption:").next().unwrap_or(message);
                return Some(format!(
                    "the pod {} finds no node: {}",
                    named(pod),
                    message.trim_end_matches('.')
                ));
            }
        }
    }
    None
}

fn failed_job(jobs: &Value) -> Option<(String, String)> {
    jobs["items"].as_array()?.iter().find_map(|job| {
        let failed = job["status"]["conditions"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|c| c["type"] == "Failed" && c["status"] == "True");
        let text = |field: &str| job["metadata"][field].as_str().map(str::to_owned);
        if failed && !runs(job) {
            text("namespace").zip(text("name"))
        } else {
            None
        }
    })
}

fn cannot_start(pods: &Value) -> Option<String> {
    pods["items"]
        .as_array()?
        .iter()
        .filter(|p| !runs(p))
        .find_map(|pod| {
            ["initContainerStatuses", "containerStatuses"]
                .iter()
                .flat_map(|list| pod["status"][list].as_array().into_iter().flatten())
                .find_map(|status| {
                    let waiting = &status["state"]["waiting"];
                    let reason = waiting["reason"].as_str()?;
                    if ["ImagePullBackOff", "ErrImagePull"].contains(&reason) {
                        let image = status["image"].as_str().unwrap_or("its image");
                        let image = image.split('@').next().unwrap_or(image);
                        // The registry's own words come last.
                        let said = waiting["message"].as_str().unwrap_or_default();
                        let said = said.trim().rsplit(": ").next().unwrap_or(said);
                        return Some(format!(
                            "the pod {} cannot pull {image}: {said}",
                            named(pod)
                        ));
                    }
                    ["CrashLoopBackOff", "CreateContainerConfigError"]
                        .contains(&reason)
                        .then(|| format!("the pod {} does not start: {reason}", named(pod)))
                })
        })
}

/// The cluster as it stands, written to `file` before the next check
/// changes it.
pub fn keep(cluster: &Cluster, file: &Path) {
    let mut text = String::new();
    for args in [
        &["get", "pods", "-A", "-o", "wide"][..],
        &["get", "jobs", "-A", "-o", "wide"],
        &["-n", "argocd", "get", "applications", "-o", "wide"],
        &["describe", "nodes"],
        &["get", "events", "-A", "--sort-by=.lastTimestamp"],
    ] {
        let out = cluster
            .kubectl_within(args, Duration::from_secs(30))
            .unwrap_or_else(|e| format!("{e:#}\n"));
        text.push_str(&format!("$ kubectl {}\n{out}\n", args.join(" ")));
    }
    if let Err(e) = std::fs::write(file, text) {
        println!("  the cluster's state could not be kept: {e}");
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_pod_with_no_room_is_named_with_the_schedulers_reason() {
        let pods = json!({ "items": [
            { "metadata": { "namespace": "a", "name": "runs" }, "status": { "conditions": [{ "type": "PodScheduled", "status": "True" }] } },
            { "metadata": { "namespace": "ax-system", "name": "ax-postgres-0" }, "status": { "conditions": [{
                "type": "PodScheduled", "status": "False", "reason": "Unschedulable",
                "message": "0/2 nodes are available: 1 Insufficient cpu, 1 node(s) had untolerated taint(s). preemption: 0/2 nodes are available."
            }] } },
        ] });
        assert_eq!(
            no_room(&pods).unwrap(),
            "the pod ax-system/ax-postgres-0 finds no node: 0/2 nodes are available: 1 Insufficient cpu, 1 node(s) had untolerated taint(s)"
        );
    }

    #[test]
    fn an_image_that_cannot_be_pulled_is_named_with_what_the_registry_says() {
        let pods = json!({ "items": [{
            "metadata": { "namespace": "argocd", "name": "argocd-redis-1" },
            "status": { "containerStatuses": [{
                "image": "public.ecr.aws/docker/library/redis:8@sha256:ef21",
                "state": { "waiting": {
                    "reason": "ImagePullBackOff",
                    "message": "Back-off pulling image \"redis\": ErrImagePull: failed to copy: unexpected status: 429 Too Many Requests"
                } }
            }] }
        }] });
        assert_eq!(
            cannot_start(&pods).unwrap(),
            "the pod argocd/argocd-redis-1 cannot pull public.ecr.aws/docker/library/redis:8: 429 Too Many Requests"
        );
    }

    #[test]
    fn a_run_that_fails_on_purpose_is_no_cause() {
        let job = |namespace: &str, name: &str| {
            json!({ "metadata": { "namespace": namespace, "name": name },
                "status": { "conditions": [{ "type": "Failed", "status": "True" }] } })
        };
        assert_eq!(
            failed_job(&json!({ "items": [job("tenir-runs-growth", "nosy-1")] })),
            None
        );
        assert_eq!(
            failed_job(
                &json!({ "items": [job("tenir-runs-growth", "nosy-1"), job("tenir-install", "agent-substrate-install")] })
            ),
            Some(("tenir-install".into(), "agent-substrate-install".into()))
        );
    }

    #[test]
    fn a_container_that_ended_badly_is_kept_once_for_each_end() {
        let pod = json!({ "items": [{
            "metadata": { "namespace": "tenir-install", "name": "install-x" },
            "status": { "containerStatuses": [
                { "name": "install", "restartCount": 2, "state": { "running": {} }, "lastState": { "terminated": { "exitCode": 1 } } },
                { "name": "fine", "restartCount": 0, "state": { "terminated": { "exitCode": 0 } } },
            ] },
        }] });
        let ends = bad_ends(&pod);
        assert_eq!(ends.len(), 1);
        assert_eq!((ends[0].restarts, ends[0].previous), (2, true));
        assert_eq!(ends[0].container, "install");
    }
}
