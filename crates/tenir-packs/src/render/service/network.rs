// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Who may call a team's services and what they may reach. The namespace is
//! closed both ways by [`nothing`], and every other policy opens one thing.
//!
//! A service's policies belong to it and not to one of its versions. A copy
//! that is ending its answers then keeps its ways out: with a policy for each
//! version, the change that takes a version away would take them too, while a
//! call to a host is still under way.
//!
//! A policy knows addresses, namespaces and labels, and no host by its name.

use std::collections::BTreeSet;

use serde_json::{Value, json};
use tenir_record::Name;
use tenir_record::agent::Caller;
use tenir_record::service::{PlacedService, ServicePhase};
use tenir_record::values::WorkloadRef;

use super::{Of, SERVICE_LABEL, VERSION_LABEL, checks, services_namespace};

/// The policy that selects every pod of the namespace and allows nothing. A
/// service's name has no dot, so no name of a service's own policy meets it.
pub const NOTHING: &str = "tenir.nothing";
/// The policy of the pods that check the services.
pub const CHECKS: &str = "tenir.checks";

/// The IPv4 addresses that are not the internet's: private and link-local
/// ranges, which hold other pods, the nodes, most clusters' API and a cloud's
/// metadata address, and those that nobody has on the internet and some
/// networks use inside. No IPv6 address is opened. The API of a cluster that
/// has a public address is one of the internet's.
const NOT_PUBLIC: [&str; 9] = [
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "100.64.0.0/10",
    "169.254.0.0/16",
    "127.0.0.0/8",
    "192.0.0.0/24",
    "198.18.0.0/15",
    "240.0.0.0/4",
];

fn policy(metadata: &Value, spec: &Value) -> Value {
    json!({
        "apiVersion": "networking.k8s.io/v1",
        "kind": "NetworkPolicy",
        "metadata": metadata,
        "spec": spec,
    })
}

/// Whoever answers name lookups on the cluster, and no other server on their
/// port: the pods of its DNS, the cache that some clusters run on each node, or
/// the cloud's own resolver. The last two have link-local addresses, such as
/// 169.254.20.10 and 169.254.169.254. A cloud's metadata service has the same
/// one as its resolver, on port 80, which this leaves closed.
pub(in crate::render) fn dns() -> Value {
    json!({
        "to": [
            {
                "namespaceSelector": namespace_is("kube-system"),
                "podSelector": { "matchExpressions": [{
                    "key": "k8s-app",
                    "operator": "In",
                    "values": ["kube-dns", "node-local-dns"],
                }] },
            },
            { "ipBlock": { "cidr": "169.254.0.0/16" } },
        ],
        "ports": [{ "protocol": "UDP", "port": 53 }, { "protocol": "TCP", "port": 53 }],
    })
}

pub(super) fn nothing(metadata: Value) -> Value {
    policy(
        &metadata,
        &json!({ "podSelector": {}, "policyTypes": ["Ingress", "Egress"] }),
    )
}

/// A check looks up a name and calls a copy of a service of the namespace. The
/// service's own policy says which checks it lets in.
pub(super) fn checks(metadata: Value) -> Value {
    policy(
        &metadata,
        &json!({
            "podSelector": { "matchExpressions": [{ "key": checks::CHECKS_LABEL, "operator": "Exists" }] },
            "policyTypes": ["Egress"],
            "egress": [
                dns(),
                { "to": [{ "podSelector": { "matchExpressions": [{ "key": SERVICE_LABEL, "operator": "Exists" }] } }] },
            ],
        }),
    )
}

/// The ports that a service's versions listen on. A policy sees the copy's own
/// port and not that of the address.
fn ports(service: &PlacedService) -> Vec<Value> {
    let ports: BTreeSet<u32> = service.versions.iter().map(|v| v.port).collect();
    ports
        .into_iter()
        .map(|port| json!({ "protocol": "TCP", "port": port }))
        .collect()
}

fn namespace_is(name: &str) -> Value {
    json!({ "matchLabels": { "kubernetes.io/metadata.name": name } })
}

/// The copies of a service, as a policy's peer. Only the GitOps engine makes
/// a pod in that namespace with that label.
fn copies_of(service: &WorkloadRef) -> Value {
    json!({
        "namespaceSelector": namespace_is(&services_namespace(&service.team)),
        "podSelector": { "matchLabels": { SERVICE_LABEL: service.name.as_str() } },
    })
}

/// The name of the policy that lets a service call `callee`.
fn calls(caller: &str, callee: &WorkloadRef) -> String {
    format!("{caller}.calls.{}.{}", callee.team, callee.name)
}

/// The policies of a service: what every copy of it may reach and which checks
/// may call it, who else may call it, and a way out to each of `placed` that
/// lists it as a caller. That is the only place where a call between two
/// services is written: a service names whom it lets in, and never whom it
/// calls.
pub(super) fn of(of: &Of<'_>, placed: &[PlacedService]) -> Result<Vec<Value>, String> {
    let service = of.service;
    let own = json!({ "matchLabels": { SERVICE_LABEL: of.name() } });
    let ports = ports(service);

    let mut egress = vec![dns()];
    if service.versions.iter().any(|v| !v.hosts.is_empty()) {
        // The gate held the hosts to the team's reach. No policy of
        // Kubernetes' can hold a pod to them.
        egress.push(json!({
            "to": [{ "ipBlock": { "cidr": "0.0.0.0/0", "except": NOT_PUBLIC } }],
            "ports": [{ "protocol": "TCP", "port": 443 }],
        }));
    }
    // A service that leaves has no version, so nothing checks or calls it.
    let into = |from: Vec<Value>| {
        if from.is_empty() || ports.is_empty() {
            json!([])
        } else {
            json!([{ "from": from, "ports": ports }])
        }
    };
    let its_checks =
        json!({ "podSelector": { "matchLabels": { checks::CHECKS_LABEL: of.name() } } });
    let mut policies = vec![policy(
        &of.metadata(&format!("{}.reach", of.name())),
        &json!({
            "podSelector": own,
            "policyTypes": ["Ingress", "Egress"],
            "ingress": into(vec![its_checks]),
            "egress": egress,
        }),
    )];

    let callers = service.callers.iter().map(|caller| match caller {
        Caller::Workload(workload) => Ok(copies_of(workload)),
        Caller::Namespace(namespace) => {
            Ok(json!({ "namespaceSelector": namespace_is(Name::as_str(namespace)) }))
        }
        Caller::Pod { namespace, .. } => Err(format!(
            "{caller}: a network policy cannot tell one account's pods from another's: write namespace:{namespace}"
        )),
    });
    let callers = callers.collect::<Result<Vec<_>, _>>()?;
    // All versions but the one that is being proven, and not the versions that
    // may be called by their ids: a copy of one that was taken away still
    // answers while its address forgets it.
    let mut open = own.clone();
    let proving: Vec<&str> = service
        .versions
        .iter()
        .filter(|v| v.phase == ServicePhase::Proving)
        .map(|v| v.id.as_str())
        .collect();
    if !proving.is_empty() {
        open["matchExpressions"] =
            json!([{ "key": VERSION_LABEL, "operator": "NotIn", "values": proving }]);
    }
    policies.push(policy(
        &of.metadata(&format!("{}.callers", of.name())),
        &json!({
            "podSelector": open,
            "policyTypes": ["Ingress"],
            "ingress": into(callers),
        }),
    ));

    let itself = Caller::Workload(service.workload.clone());
    for callee in placed.iter().filter(|s| s.callers.contains(&itself)) {
        let mut way = json!({ "to": [copies_of(&callee.workload)] });
        // One that leaves no longer says its ports. Its own policy still
        // decides what it lets in.
        let ports = self::ports(callee);
        if !ports.is_empty() {
            way["ports"] = json!(ports);
        }
        policies.push(policy(
            &of.metadata(&calls(of.name(), &callee.workload)),
            &json!({ "podSelector": own, "policyTypes": ["Egress"], "egress": [way] }),
        ));
    }
    Ok(policies)
}
