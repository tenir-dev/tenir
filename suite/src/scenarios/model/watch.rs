// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a scenario of models or of services keeps of its run, and what it measures: its own
//! lines and files, what the node used, and whether the cluster's pods stay
//! as they are.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use tenir_githost::Files;

use super::minutes;
use crate::cluster::Cluster;

/// What a scenario saw, kept under `<work>/<name of the scenario>`.
pub struct Trace {
    dir: PathBuf,
    lines: Mutex<Vec<String>>,
    parts: Mutex<Vec<(String, Instant)>>,
    answers: Mutex<u32>,
    step: Mutex<String>,
}

impl Trace {
    /// An empty folder of this name in the suite's work directory. The
    /// workflow keeps every one whose name starts with `model-` or
    /// `service-`.
    pub fn start(cluster: &Cluster, name: &str) -> anyhow::Result<Self> {
        let dir = cluster.work.join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        Ok(Self {
            dir,
            lines: Mutex::default(),
            parts: Mutex::default(),
            answers: Mutex::default(),
            step: Mutex::default(),
        })
    }

    /// A line of the scenario's own output, printed and kept with its time.
    pub fn say(&self, line: impl AsRef<str>) {
        let line = line.as_ref();
        println!("  {line}");
        let at = jiff::Timestamp::now().strftime("%H:%M:%S");
        let mut lines = self.lines.lock().unwrap_or_else(|p| p.into_inner());
        lines.push(format!("{at} {line}"));
        self.write("summary.txt", &(lines.join("\n") + "\n"));
    }

    /// Begins a part of the scenario, and ends the one before.
    pub fn part(&self, name: &str) {
        self.say(format!("-- {name}"));
        let mut parts = self.parts.lock().unwrap_or_else(|p| p.into_inner());
        parts.push((name.to_owned(), Instant::now()));
    }

    /// Says how long each part took, up to now.
    pub fn times(&self) {
        let parts = self.parts.lock().unwrap_or_else(|p| p.into_inner()).clone();
        for (i, (name, began)) in parts.iter().enumerate() {
            let ended = parts.get(i + 1).map_or_else(Instant::now, |next| next.1);
            self.say(format!("TOOK: {} s, {name}", (ended - *began).as_secs()));
        }
    }

    /// The number of the next answer that is kept.
    pub fn next(&self) -> u32 {
        let mut answers = self.answers.lock().unwrap_or_else(|p| p.into_inner());
        *answers += 1;
        *answers
    }

    pub fn write(&self, path: &str, text: &str) {
        let file = self.dir.join(path);
        if let Some(parent) = file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(e) = std::fs::write(&file, text) {
            println!("  could not keep {path}: {e}");
        }
    }

    /// Begins a step of the record: what is seen from now on goes into a
    /// folder of this name.
    pub fn step(&self, name: &str) {
        name.clone_into(&mut self.step.lock().unwrap_or_else(|p| p.into_inner()));
    }

    /// Writes into the folder of the step.
    pub fn seen(&self, path: &str, text: &str) {
        let step = self.step.lock().unwrap_or_else(|p| p.into_inner()).clone();
        self.write(&format!("{step}/{path}"), text);
    }

    /// The record's files, as the step commits them.
    pub fn keep(&self, files: &Files) {
        for (path, bytes) in files {
            if let Some(bytes) = bytes {
                self.seen(&format!("record/{path}"), &String::from_utf8_lossy(bytes));
            }
        }
    }

    /// What kubectl printed, or why it printed nothing, kept at `path`.
    fn kubectl(&self, cluster: &Cluster, path: &str, args: &[&str]) {
        let text = match cluster.kubectl_within(args, minutes(1)) {
            Ok(out) => out,
            Err(e) => format!("kubectl {}: {e:#}\n", args.join(" ")),
        };
        self.write(path, &text);
    }

    /// Every pod's logs, every Event, and every object of the kinds that
    /// Tenir or an operator makes here. No Secret is read.
    pub fn collect(&self, cluster: &Cluster) {
        const KINDS: &str = "deployments,statefulsets,daemonsets,replicasets,jobs,cronjobs,horizontalpodautoscalers,pods,services,endpointslices,configmaps,serviceaccounts,roles,rolebindings,networkpolicies,resourcequotas,persistentvolumeclaims,poddisruptionbudgets";
        self.kubectl(
            cluster,
            "cluster/pods.txt",
            &["get", "pods", "-A", "-o", "wide"],
        );
        self.kubectl(cluster, "cluster/nodes.txt", &["describe", "nodes"]);
        for (file, kinds) in [
            ("applications", "applications.argoproj.io"),
            (
                "models",
                "llminferenceservices.serving.kserve.io,llminferenceserviceconfigs.serving.kserve.io,inferencepools.inference.networking.k8s.io,inferenceobjectives.llm-d.ai",
            ),
            (
                "certificates",
                "certificates.cert-manager.io,certificaterequests.cert-manager.io,issuers.cert-manager.io",
            ),
            (
                "volumes-and-namespaces",
                "persistentvolumes,storageclasses,namespaces",
            ),
        ] {
            self.kubectl(
                cluster,
                &format!("cluster/{file}.yaml"),
                &["get", kinds, "-A", "-o", "yaml"],
            );
        }
        if let Ok(node) = cluster.kubectl(&["describe", "nodes"]) {
            for line in requested(&node) {
                self.say(format!("ASKED FOR, of the node: {line}"));
            }
        }
        let namespaces = cluster
            .kubectl(&[
                "get",
                "namespaces",
                "-o",
                "jsonpath={.items[*].metadata.name}",
            ])
            .unwrap_or_default();
        for namespace in namespaces.split_whitespace() {
            let within = ["-n", namespace];
            self.kubectl(
                cluster,
                &format!("events/{namespace}.txt"),
                &[
                    &within[..],
                    &["get", "events", "--sort-by=.lastTimestamp", "-o", "wide"],
                ]
                .concat(),
            );
            self.kubectl(
                cluster,
                &format!("objects/{namespace}.yaml"),
                &[&within[..], &["get", KINDS, "-o", "yaml"]].concat(),
            );
            let pods = cluster
                .kubectl(
                    &[
                        &within[..],
                        &["get", "pods", "-o", "jsonpath={range .items[*]}{.metadata.name} {.status.containerStatuses[*].restartCount}{\"\\n\"}{end}"],
                    ]
                    .concat(),
                )
                .unwrap_or_default();
            for line in pods.lines() {
                let mut words = line.split_whitespace();
                let Some(pod) = words.next() else { continue };
                let logs = ["logs", pod, "--all-containers", "--prefix", "--timestamps"];
                self.kubectl(
                    cluster,
                    &format!("logs/{namespace}/{pod}.log"),
                    &[&within[..], &logs].concat(),
                );
                if words.any(|restarts| restarts != "0") {
                    self.kubectl(
                        cluster,
                        &format!("logs/{namespace}/{pod}.previous.log"),
                        &[&within[..], &logs, &["--previous"]].concat(),
                    );
                }
            }
        }
    }
}

/// Runs a scenario of models under this name, and keeps what it saw whether it
/// passes or not.
pub async fn watched(
    cluster: &Cluster,
    name: &str,
    scenario: impl AsyncFnOnce(&Trace, &Load) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let trace = Trace::start(cluster, name)?;
    let load = Load::start(cluster);
    let outcome = scenario(&trace, &load).await;
    if let Err(e) = &outcome {
        trace.say(format!("FAILED: {e:#}"));
    }
    trace.part("what is kept of the run");
    load.told(&trace, "the whole scenario", Duration::ZERO);
    trace.collect(cluster);
    trace.times();
    outcome
}

/// The lines of `kubectl describe nodes` that say what the pods of the node
/// ask for, with the resources' names.
fn requested(described: &str) -> Vec<String> {
    described
        .lines()
        .skip_while(|line| !line.starts_with("Allocated resources:"))
        .take_while(|line| !line.starts_with("Events:"))
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|line| {
            ["cpu ", "memory ", "nvidia.com/gpu "]
                .iter()
                .any(|resource| line.starts_with(resource))
        })
        .collect()
}

/// The namespaces that neither Tenir nor what it installs has a pod in: how
/// often theirs restarted while the cluster came up says nothing.
const NOT_TENIRS: [&str; 3] = ["kube-system", "local-path-storage", "tenir-suite"];

/// One pod of the cluster, as a look found it.
#[derive(Debug, Clone, PartialEq)]
pub struct Pod {
    uid: String,
    phase: String,
    pub restarts: u64,
    waits: Option<String>,
}

pub fn pods(cluster: &Cluster) -> anyhow::Result<BTreeMap<String, Pod>> {
    let list = cluster.kubectl(&["get", "pods", "-A", "-o", "json"])?;
    Ok(pods_of(&serde_json::from_str(&list)?))
}

fn pods_of(list: &Value) -> BTreeMap<String, Pod> {
    let mut pods = BTreeMap::new();
    for pod in list["items"].as_array().into_iter().flatten() {
        let (metadata, status) = (&pod["metadata"], &pod["status"]);
        let word = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        let containers: Vec<&Value> = ["initContainerStatuses", "containerStatuses"]
            .iter()
            .filter_map(|list| status[*list].as_array())
            .flatten()
            .collect();
        pods.insert(
            format!(
                "{}/{}",
                word(&metadata["namespace"]),
                word(&metadata["name"])
            ),
            Pod {
                uid: word(&metadata["uid"]),
                phase: word(&status["phase"]),
                restarts: containers
                    .iter()
                    .filter_map(|c| c["restartCount"].as_u64())
                    .sum(),
                waits: containers
                    .iter()
                    .find_map(|c| c["state"]["waiting"]["reason"].as_str())
                    .map(str::to_owned),
            },
        );
    }
    pods
}

/// What is wrong with the cluster's pods after a time in which nobody touched
/// it: a pod that failed, that restarted in that time, that waits to be started
/// again or for an image that does not come, and one that another took the
/// place of. A Job's pod that is done may go.
///
/// So is a pod that restarted more than once since its start, but for one that
/// is done, because the Jobs that wait for a webhook are made to be tried
/// again, and for those of [`NOT_TENIRS`].
pub fn unsteady(before: &BTreeMap<String, Pod>, after: &BTreeMap<String, Pod>) -> Vec<String> {
    let mut wrong = Vec::new();
    for (name, was) in before {
        if was.phase != "Succeeded" && after.get(name).is_none_or(|pod| pod.uid != was.uid) {
            wrong.push(format!("{name} was replaced"));
        }
    }
    for (name, pod) in after {
        let earlier = before.get(name).filter(|was| was.uid == pod.uid);
        let since = pod.restarts - earlier.map_or(0, |was| was.restarts.min(pod.restarts));
        if pod.phase == "Failed" {
            wrong.push(format!("{name} failed"));
        } else if since > 0 {
            wrong.push(format!("{name} restarted {since} times in that time"));
        } else if pod.restarts > 1 && counts_since_its_start(name, pod) {
            wrong.push(format!("{name} restarted {} times", pod.restarts));
        }
        if let Some(waits) = pod.waits.as_deref().filter(|w| w.ends_with("BackOff")) {
            wrong.push(format!("{name} is in {waits}"));
        }
    }
    wrong
}

fn counts_since_its_start(name: &str, pod: &Pod) -> bool {
    let namespace = name.split('/').next().unwrap_or_default();
    pod.phase != "Succeeded" && !NOT_TENIRS.contains(&namespace)
}

/// What the node uses, looked at every ten seconds as its kubelet counts it.
pub struct Load {
    began: Instant,
    stop: Arc<AtomicBool>,
    looks: Arc<Mutex<Vec<Look>>>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Look {
    at: Duration,
    /// Thousandths of a CPU, and MiB of memory that cannot be given back.
    cpu: f64,
    memory: f64,
}

impl Load {
    pub fn start(cluster: &Cluster) -> Self {
        let load = Self {
            began: Instant::now(),
            stop: Arc::default(),
            looks: Arc::default(),
        };
        let own = Cluster {
            work: cluster.work.clone(),
            kubeconfig: cluster.kubeconfig.clone(),
            context: cluster.context.clone(),
        };
        let (began, stop, looks) = (load.began, load.stop.clone(), load.looks.clone());
        std::thread::spawn(move || {
            let mut node = None;
            while !stop.load(Ordering::SeqCst) {
                if node.is_none() {
                    node = own
                        .kubectl(&["get", "nodes", "-o", "jsonpath={.items[0].metadata.name}"])
                        .ok();
                }
                let summary = node.as_ref().and_then(|node| {
                    let path = format!("/api/v1/nodes/{node}/proxy/stats/summary");
                    let text = own.kubectl(&["get", "--raw", &path]).ok()?;
                    serde_json::from_str::<Value>(&text).ok()
                });
                if let Some((cpu, memory)) = summary.as_ref().and_then(used) {
                    let at = began.elapsed();
                    let mut looks = looks.lock().unwrap_or_else(|p| p.into_inner());
                    looks.push(Look { at, cpu, memory });
                }
                std::thread::sleep(Duration::from_secs(10));
            }
        });
        load
    }

    pub fn elapsed(&self) -> Duration {
        self.began.elapsed()
    }

    /// Says what the node used since `from`, and keeps every look so far.
    pub fn told(&self, trace: &Trace, over: &str, from: Duration) {
        let looks = self.looks.lock().unwrap_or_else(|p| p.into_inner());
        let mut table = String::from("seconds,cpu_millicores,memory_mib\n");
        for look in looks.iter() {
            table.push_str(&format!(
                "{},{:.0},{:.0}\n",
                look.at.as_secs(),
                look.cpu,
                look.memory
            ));
        }
        trace.write("load.csv", &table);
        trace.say(load_of(&looks, over, from));
    }
}

impl Drop for Load {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// The node's CPU and memory in a kubelet's summary.
fn used(summary: &Value) -> Option<(f64, f64)> {
    let node = &summary["node"];
    Some((
        node["cpu"]["usageNanoCores"].as_f64()? / 1e6,
        node["memory"]["workingSetBytes"].as_f64()? / f64::from(1 << 20),
    ))
}

fn load_of(looks: &[Look], over: &str, from: Duration) -> String {
    let within: Vec<&Look> = looks.iter().filter(|look| look.at >= from).collect();
    if within.is_empty() {
        return format!("USED, over {over}: not measured");
    }
    let of = |value: fn(&Look) -> f64| {
        let most = within.iter().map(|l| value(l)).fold(0.0, f64::max);
        let mean = within.iter().map(|l| value(l)).sum::<f64>() / within.len() as f64;
        (mean, most)
    };
    let (cpu, memory) = (of(|l| l.cpu / 1000.0), of(|l| l.memory / 1024.0));
    format!(
        "USED, over {over}: {:.2} CPUs on average and {:.2} at most, {:.1} GiB of memory on average and {:.1} at most ({} looks)",
        cpu.0,
        cpu.1,
        memory.0,
        memory.1,
        within.len()
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn look_at(
        namespace: &str,
        uid: &str,
        phase: &str,
        restarts: u64,
        waits: Option<&str>,
    ) -> BTreeMap<String, Pod> {
        let state = waits.map_or(
            json!({ "running": {} }),
            |reason| json!({ "waiting": { "reason": reason } }),
        );
        pods_of(&json!({ "items": [{
            "metadata": { "namespace": namespace, "name": "controller", "uid": uid },
            "status": {
                "phase": phase,
                "containerStatuses": [{ "restartCount": restarts, "state": state }],
            },
        }] }))
    }

    /// Restarts from the time in which the cluster came up are held against
    /// neither a Job's pod that is done nor a pod that is not Tenir's; those of
    /// the quiet time are held against every pod.
    #[test]
    fn a_job_that_was_tried_again_and_the_clusters_own_pods_are_steady() {
        for (namespace, phase) in [
            ("kserve", "Succeeded"),
            ("kube-system", "Running"),
            ("local-path-storage", "Running"),
            ("tenir-suite", "Running"),
        ] {
            let look = |restarts| look_at(namespace, "a", phase, restarts, None);
            assert!(unsteady(&look(5), &look(5)).is_empty(), "{namespace}");
            assert_eq!(
                unsteady(&look(5), &look(6)),
                [format!(
                    "{namespace}/controller restarted 1 times in that time"
                )]
            );
        }
    }

    #[test]
    fn a_pod_that_fails_restarts_or_is_replaced_is_unsteady() {
        let look = |uid: &str, phase: &str, restarts: u64, waits: Option<&str>| {
            look_at("kserve", uid, phase, restarts, waits)
        };
        let steady = look("a", "Running", 1, None);
        assert!(unsteady(&steady, &steady).is_empty());
        for (after, why) in [
            (
                look("a", "Running", 2, None),
                "restarted 1 times in that time",
            ),
            (look("b", "Running", 0, None), "was replaced"),
            (look("a", "Failed", 1, None), "failed"),
            (
                look("a", "Running", 1, Some("CrashLoopBackOff")),
                "is in CrashLoopBackOff",
            ),
            (BTreeMap::new(), "was replaced"),
        ] {
            assert_eq!(
                unsteady(&steady, &after),
                [format!("kserve/controller {why}")]
            );
        }
        // Restarts from before that time count too, when there was more than
        // one, and a Job's pod that is done may go.
        let twice = look("a", "Running", 2, None);
        assert_eq!(
            unsteady(&twice, &twice),
            ["kserve/controller restarted 2 times"]
        );
        let done = look("a", "Succeeded", 0, None);
        assert!(unsteady(&done, &BTreeMap::new()).is_empty());
    }

    #[test]
    fn the_load_is_told_with_its_peak_and_what_pods_ask_for() {
        let summary = json!({ "node": {
            "cpu": { "usageNanoCores": 1_500_000_000u64 },
            "memory": { "workingSetBytes": 2_147_483_648u64 },
        } });
        assert_eq!(used(&summary), Some((1500.0, 2048.0)));
        let look = |at, cpu, memory| Look {
            at: Duration::from_secs(at),
            cpu,
            memory,
        };
        let looks = [
            look(0, 3000.0, 1024.0),
            look(10, 500.0, 2048.0),
            look(20, 1500.0, 4096.0),
        ];
        assert_eq!(
            load_of(&looks, "a minute", Duration::from_secs(10)),
            "USED, over a minute: 1.00 CPUs on average and 1.50 at most, 3.0 GiB of memory on average and 4.0 at most (2 looks)"
        );
        let described = "Capacity:\n  cpu:  4\nAllocated resources:\n  (Total limits may be over 100 percent.)\n  Resource  Requests  Limits\n  cpu       1550m (38%)  100m (2%)\n  memory    1486Mi (9%)  0 (0%)\nEvents:\n  cpu nothing\n";
        assert_eq!(
            requested(described),
            ["cpu 1550m (38%) 100m (2%)", "memory 1486Mi (9%) 0 (0%)"]
        );
    }
}
