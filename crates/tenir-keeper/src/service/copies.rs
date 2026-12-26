// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The copies of a version of a service: how many answer on its ready path,
//! and why the others do not, in the words of whoever can mend it.

use k8s_openapi::api::core::v1::Pod;
use serde::{Deserialize, Serialize};
use tenir_packs::render::service::{
    SERVICE_LABEL, VERSION_LABEL, services_namespace, version_name,
};
use tenir_record::charter::Charter;
use tenir_record::service::{PlacedService, ServiceVersion};
use tenir_record::values::Timestamp;

use super::on_cluster::Shown;
use super::rounds::{label, name};
use crate::checks::platform::{PullWait, judge, kubelet_cause};
use crate::checks::waits::{self, Cause, Cure, Seen, quote};

/// What a service waits for, and who can end that.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Waits {
    pub what: String,
    /// `ops`, or the team's name. Nobody has to do anything where it is left
    /// out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub whom: Option<String>,
}

/// The copies of one version, as the cluster has them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Copies {
    /// Whether its Deployment is on the cluster.
    pub there: bool,
    /// How many answer.
    pub ready: u32,
    /// How many there should be now, by the cluster's own count where
    /// something scales them.
    pub wanted: u32,
    /// Why some do not answer, where the cluster says it.
    pub waits: Option<Waits>,
}

/// The copies of `version`, by what the namespace of its team holds.
pub fn copies(
    service: &PlacedService,
    version: &ServiceVersion,
    charter: &Charter,
    shown: &Shown,
    now: Timestamp,
) -> Copies {
    let called = version_name(service, version);
    let mut all = shown.deployments.iter();
    let Some(found) = all.find(|d| name(&d.metadata) == called) else {
        return Copies {
            wanted: version.at_least,
            ..Copies::default()
        };
    };
    let count = |n: Option<i32>| n.and_then(|n| u32::try_from(n).ok());
    let status = found.status.as_ref();
    let ready = count(status.and_then(|s| s.ready_replicas)).unwrap_or(0);
    let wanted = count(found.spec.as_ref().and_then(|s| s.replicas)).unwrap_or(version.at_least);
    Copies {
        there: true,
        ready,
        wanted,
        waits: (ready < wanted)
            .then(|| why(service, version, charter, shown, now))
            .flatten(),
    }
}

/// What the namespace says of the copies of `version` alone.
fn only(service: &PlacedService, version: &ServiceVersion, shown: &Shown) -> Seen {
    let of_version = |pod: &&Pod| {
        label(&pod.metadata, SERVICE_LABEL) == service.workload.name.as_str()
            && label(&pod.metadata, VERSION_LABEL) == version.id
    };
    let pods: Vec<Pod> = shown.pods.iter().filter(of_version).cloned().collect();
    let sets = format!("{}-", version_name(service, version));
    let events = shown.events.iter().filter(|event| {
        let about = &event.involved_object;
        let called = about.name.as_deref().unwrap_or_default();
        match about.kind.as_deref() {
            Some("ReplicaSet") => called.starts_with(&sets),
            Some("Pod") => pods.iter().any(|p| name(&p.metadata) == called),
            _ => false,
        }
    });
    Seen {
        events: events.cloned().collect(),
        claims: Vec::new(),
        pods,
    }
}

/// What the kubelet says of a container that it cannot make.
fn config_error(there: &Seen) -> Option<&str> {
    let pods = there.pods.iter();
    pods.filter(|p| p.metadata.deletion_timestamp.is_none())
        .filter_map(|pod| pod.status.as_ref())
        .flat_map(|s| s.container_statuses.iter().flatten())
        .filter_map(|c| c.state.as_ref()?.waiting.as_ref())
        .find(|w| w.reason.as_deref() == Some("CreateContainerConfigError"))?
        .message
        .as_deref()
}

/// The first thing that keeps a copy from answering.
fn why(
    service: &PlacedService,
    version: &ServiceVersion,
    charter: &Charter,
    shown: &Shown,
    now: Timestamp,
) -> Option<Waits> {
    let there = only(service, version, shown);
    let team = &service.workload.team;
    let namespace = services_namespace(team);
    let ops = |what: String| Waits {
        what,
        whom: Some("ops".to_owned()),
    };
    let theirs = |what: String| Waits {
        what,
        whom: Some(team.to_string()),
    };
    if let Some(message) = config_error(&there) {
        for credential in &version.credentials {
            let (secret, key) = (&credential.name, &credential.key);
            if message.contains("find key") && message.contains(&format!("/{secret}")) {
                return Some(ops(format!(
                    "its copies wait for the key `{key}` of the Secret {secret}, which ops add in {namespace}"
                )));
            }
            if message.contains("not found") && message.contains(&format!("\"{secret}\"")) {
                return Some(ops(format!(
                    "its copies wait for the Secret {secret}, which ops make in {namespace} with the key `{key}`"
                )));
            }
        }
        if message.contains("image will run as root") {
            return Some(theirs(format!(
                "its image runs as root, and a service may not: {team} gives the image another user, by its number"
            )));
        }
        if message.contains("has non-numeric user") {
            return Some(theirs(format!(
                "its image names its user, and the cluster cannot tell that this is not root: {team} writes the user's number into the image"
            )));
        }
    }
    let pulls = |waits: Vec<PullWait>| {
        let judged = |wait: PullWait| {
            let cause = judge(&wait.image, kubelet_cause(&wait).as_deref());
            (wait, cause)
        };
        waits.into_iter().map(judged).collect()
    };
    let first = waits::first(&namespace, &there, now.as_jiff(), pulls)?;
    let said = first.said.as_ref().map(|(_, words)| words.as_str());
    let because = said.map(|said| format!(": `{said}`")).unwrap_or_default();
    Some(match first.cause {
        Cause::Image { refused: true } => {
            let services = charter.services.as_ref();
            let secret = services.and_then(|s| s.pull_secret.as_ref());
            ops(match secret {
                Some(secret) => format!(
                    "the registry does not let the cluster pull its image{because}. Ops see to it that the Secret {secret} in {namespace} holds a sign-in to that registry"
                ),
                None => format!(
                    "the registry does not let the cluster pull its image{because}. Ops make a Secret with a sign-in to that registry in {namespace}, and name it as services.pullSecret in charter/{}.yaml",
                    charter.cluster
                ),
            })
        }
        Cause::Image { refused: false } if first.cure == Cure::Someone => theirs(format!(
            "the cluster cannot pull its image{because}. {team} sees to it that the registry has it"
        )),
        Cause::Image { refused: false } => Waits {
            what: format!("the cluster has not pulled its image yet{because}"),
            whom: None,
        },
        Cause::Room => {
            let what = format!(
                "no node has room for a copy of {} CPU and {}{because}",
                version.cpu.as_str(),
                version.memory.as_str()
            );
            if first.cure == Cure::Someone {
                ops(format!("{what}. Ops add a node, or free one"))
            } else {
                Waits { what, whom: None }
            }
        }
        Cause::Refused => {
            let what = format!("the cluster does not let its copies in{because}");
            if first.cure == Cure::Someone {
                ops(format!(
                    "{what}. Ops look at what refuses them in {namespace}"
                ))
            } else {
                Waits { what, whom: None }
            }
        }
        Cause::Crash { ref pod, .. } => {
            if killed_for_memory(&there, pod) {
                theirs(format!(
                    "a copy ends again and again, since it takes more memory than its {}: {team} gives it more, as allocation.memory",
                    version.memory.as_str()
                ))
            } else {
                let code = exit_code(&there, pod);
                let code = code.map(|code| format!(", the last time with exit code {code}"));
                theirs(format!(
                    "a copy ends again and again{}: {team} reads why in its log, with `kubectl logs --previous -n {namespace} {pod}`",
                    code.unwrap_or_default()
                ))
            }
        }
        Cause::Start => Waits {
            what: format!("a copy cannot start yet{because}"),
            whom: None,
        },
        Cause::NotReady => Waits {
            what: format!("a copy runs and is not ready{because}"),
            whom: None,
        },
        Cause::Volume { .. } | Cause::Unsaid => return None,
    })
}

/// How a container of `pod` ended the last time.
fn last_end<'a>(
    there: &'a Seen,
    pod: &str,
) -> Option<&'a k8s_openapi::api::core::v1::ContainerStateTerminated> {
    let mut pods = there.pods.iter();
    let status = pods.find(|p| name(&p.metadata) == pod)?.status.as_ref()?;
    let mut containers = status.container_statuses.iter().flatten();
    containers.find_map(|c| {
        let states = [&c.state, &c.last_state].into_iter().flatten();
        states.filter_map(|s| s.terminated.as_ref()).next()
    })
}

fn killed_for_memory(there: &Seen, pod: &str) -> bool {
    let end = last_end(there, pod);
    end.is_some_and(|end| end.reason.as_deref() == Some("OOMKilled"))
}

fn exit_code(there: &Seen, pod: &str) -> Option<i32> {
    last_end(there, pod).map(|end| end.exit_code)
}

/// Why no round of the schedule of `service` has told anything lately, where
/// the cluster gives a reason: somebody suspended it, it is gone, or the
/// cluster does not let its pods in.
pub fn unchecked(service: &PlacedService, shown: &Shown) -> Option<Waits> {
    let namespace = services_namespace(&service.workload.team);
    let called = tenir_packs::render::service::checks::schedule_name(service);
    let ops = |what: String| {
        Some(Waits {
            what,
            whom: Some("ops".to_owned()),
        })
    };
    let mut all = shown.schedules.iter();
    let Some(schedule) = all.find(|s| name(&s.metadata) == called) else {
        return ops(format!(
            "its schedule, the CronJob {called}, is not in {namespace}. Ops look at whether Argo CD has applied tenir-services"
        ));
    };
    if schedule.spec.suspend == Some(true) {
        return ops(format!(
            "somebody suspended its schedule, the CronJob {called} in {namespace}. Ops let it go on"
        ));
    }
    let rounds = format!("{called}-");
    let mut refused: Vec<_> = shown
        .events
        .iter()
        .filter(|event| {
            let about = &event.involved_object;
            about.kind.as_deref() == Some("Job")
                && about
                    .name
                    .as_deref()
                    .is_some_and(|n| n.starts_with(&rounds))
                && event.reason.as_deref() == Some("FailedCreate")
        })
        .collect();
    refused.sort_by_key(|event| waits::last_seen(event));
    let said = refused.last().and_then(|e| quote(e.message.as_deref()?))?;
    ops(format!(
        "the cluster does not let its checks in: `{said}`. Ops look at what refuses them in {namespace}"
    ))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::service::tests::{checkout, deployment, pod, record, shown};

    /// What is said of `checkout`, one copy of which is as `status`, with
    /// these events of it.
    fn says(status: Value, events: &[Value]) -> Option<Waits> {
        let (record, _) = record();
        let charter = record.charters.values().next().unwrap();
        let service = checkout();
        let version = &service.versions[0];
        let mut there = shown(&[deployment("checkout-a49eb7ec", 2, 1)], &[]);
        there.pods = vec![pod("checkout-a49eb7ec-7d9-x", "a49eb7ec", status)];
        let events = events.iter().cloned();
        there.events = events.map(|e| serde_json::from_value(e).unwrap()).collect();
        let now = Timestamp::parse("2026-12-26T14:05:00Z").unwrap();
        let copies = copies(&service, version, charter, &there, now);
        assert_eq!((copies.ready, copies.wanted), (1, 2));
        copies.waits
    }

    fn waiting(reason: &str, message: &str) -> Value {
        json!({ "phase": "Pending", "containerStatuses": [{
            "name": "service", "image": "ghcr.io/acme/shop/checkout", "imageID": "",
            "ready": false, "restartCount": 0,
            "state": { "waiting": { "reason": reason, "message": message } },
        }] })
    }

    fn ended(reason: &str, code: i32) -> Value {
        json!({ "phase": "Running", "containerStatuses": [{
            "name": "service", "image": "ghcr.io/acme/shop/checkout", "imageID": "",
            "ready": false, "restartCount": 4,
            "state": { "waiting": { "reason": "CrashLoopBackOff", "message": "back-off" } },
            "lastState": { "terminated": { "exitCode": code, "reason": reason } },
        }] })
    }

    /// The kubelet's words for a missing Secret and for a user are those that
    /// Kubernetes 1.34 and 1.37 say.
    #[test]
    fn each_reason_says_who_mends_it_and_how() {
        let said = [
            waiting(
                "CreateContainerConfigError",
                "secret \"shop-stripe\" not found",
            ),
            waiting(
                "CreateContainerConfigError",
                "couldn't find key token in Secret tenir-services-shop/shop-stripe",
            ),
            waiting(
                "CreateContainerConfigError",
                "container has runAsNonRoot and image will run as root (pod: \"x\", container: service)",
            ),
            waiting(
                "CreateContainerConfigError",
                "container has runAsNonRoot and image has non-numeric user (nobody), cannot verify user is non-root (pod: \"x\", container: service)",
            ),
            waiting(
                "ErrImagePull",
                "failed to pull and unpack image: 401 Unauthorized",
            ),
            waiting(
                "ErrImagePull",
                "ghcr.io/acme/shop/checkout: manifest unknown",
            ),
            json!({ "phase": "Pending", "conditions": [{
                "type": "PodScheduled", "status": "False", "reason": "Unschedulable",
                "message": "0/3 nodes are available: 3 Insufficient cpu.",
                "lastTransitionTime": "2026-12-26T13:00:00Z",
            }] }),
            ended("OOMKilled", 137),
            ended("Error", 1),
        ];
        let said: Vec<String> = said
            .into_iter()
            .map(|status| {
                let waits = says(status, &[]).unwrap();
                format!("{}: {}", waits.whom.unwrap_or_default(), waits.what)
            })
            .collect();
        insta::assert_snapshot!(said.join("\n"));
    }

    #[test]
    fn a_quota_that_refuses_a_copy_is_for_ops() {
        let refused = json!({
            "metadata": { "name": "e" }, "reason": "FailedCreate", "type": "Warning",
            "involvedObject": { "kind": "ReplicaSet", "name": "checkout-a49eb7ec-7d9" },
            "message": "pods \"checkout-a49eb7ec-7d9-\" is forbidden: exceeded quota: tenir-services",
            "lastTimestamp": "2026-12-26T14:04:00Z",
        });
        let waits = says(
            json!({ "phase": "Running" }),
            std::slice::from_ref(&refused),
        )
        .unwrap();
        assert_eq!(waits.whom.as_deref(), Some("ops"));
        assert!(waits.what.contains("exceeded quota"), "{}", waits.what);
        // One of another service is none of this one's.
        let mut other = refused;
        other["involvedObject"]["name"] = json!("cart-a49eb7ec-7d9");
        let waits = says(json!({ "phase": "Running" }), &[other]);
        assert_eq!(waits, None);
    }

    /// Several copies too few, and nothing that says why: no guess is made.
    #[test]
    fn nothing_is_said_where_the_cluster_says_nothing() {
        assert_eq!(says(json!({ "phase": "Pending" }), &[]), None);
    }
}
