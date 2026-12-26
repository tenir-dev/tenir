// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The Jobs by which the keeper proves a version of a service, and the guard
//! on its right to start them, rendered from `fixtures/packs/services`. The
//! guard's rules are evaluated here, on such a Job and on what is not one.
//! Nothing here has run on a cluster.

use std::path::Path;
use std::sync::Arc;

use cel::extractors::This;
use k8s_openapi::api::admissionregistration::v1::{
    ValidatingAdmissionPolicy, ValidatingAdmissionPolicyBinding,
};
use k8s_openapi::api::rbac::v1::{Role, RoleBinding};
use serde_json::{Value, json};
use tenir_packs::Index;
use tenir_packs::render::service::{checks, guard};
use tenir_packs::render::{ArgoCd, Generated, render};
use tenir_record::service::{PlacedService, ServicePhase};
use tenir_record::values::{ImageRef, WorkloadRef};
use tenir_record::{Name, Platform, Snapshot};

const NAMESPACE: &str = "tenir-services-shop";
const GUARD: &str = "platform/lab/system/tenir-services-shop/guard.yaml";
const RIGHT: &str = "platform/lab/system/tenir-services-shop/keeper.yaml";
const POD: &str = "/spec/template/spec";
const CHECK: &str = "/spec/template/spec/containers/0";
/// Tenir's image, as the fixture's component names it.
const TENIR: &str = "ghcr.io/tenir-dev/tenir:0.9.0@sha256:1111111111111111111111111111111111111111111111111111111111111111";

fn lab() -> Name {
    Name::new("lab").unwrap()
}

/// The fixture's record with the services that `edit` leaves.
fn record(edit: impl Fn(&mut Platform)) -> Snapshot {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/packs/services");
    let (mut record, errors) = Snapshot::from_dir(&root).expect("readable");
    assert!(errors.is_empty(), "{errors:#?}");
    let platform = record.platforms.get_mut(&lab()).unwrap();
    edit(platform);
    for version in platform.services.iter_mut().flat_map(|s| &mut s.versions) {
        version.id = version.computed_id();
    }
    record
}

/// The version that serves in the first place, and another in the second.
fn beside(first: ServicePhase, second: ServicePhase) -> Snapshot {
    record(|platform| {
        let versions = &mut platform.services[0].versions;
        let mut next = versions[0].clone();
        next.image = ImageRef::parse(&format!(
            "ghcr.io/acme/shop/checkout@sha256:{}",
            "7be1".repeat(16)
        ))
        .unwrap();
        next.promise.scenarios.pop_last();
        (versions[0].phase, next.phase) = (first, second);
        versions.push(next);
    })
}

fn services(record: &Snapshot) -> &[PlacedService] {
    &record.platforms[&lab()].services
}

fn rendered(record: &Snapshot) -> Generated {
    let packs = Index::builtin().expect("the packs in packs/ load");
    render(record, &lab(), &packs, &ArgoCd).unwrap_or_else(|e| panic!("{e:#?}"))
}

fn objects(tree: &Generated, path: &str) -> Vec<Value> {
    let file = tree.files.iter().find(|(p, _)| p.to_string() == path);
    let (_, bytes) = file.unwrap_or_else(|| panic!("no {path}"));
    serde_saphyr::from_multiple(std::str::from_utf8(bytes).unwrap()).unwrap()
}

fn object(tree: &Generated, path: &str, kind: &str) -> Value {
    let mut found = objects(tree, path)
        .into_iter()
        .filter(|o| o["kind"] == kind);
    let one = found
        .next()
        .unwrap_or_else(|| panic!("no {kind} in {path}"));
    assert_eq!(found.next(), None, "one {kind} in {path}");
    one
}

fn policy(record: &Snapshot) -> Value {
    object(&rendered(record), GUARD, "ValidatingAdmissionPolicy")
}

/// The object as its type reads it, which loses no field of it.
fn typed<T: serde::de::DeserializeOwned + serde::Serialize>(object: &Value) -> T {
    let read: T = serde_json::from_value(object.clone()).unwrap();
    assert_eq!(&serde_json::to_value(&read).unwrap(), object);
    read
}

/// The Job that proves a version of the first service.
fn job(record: &Snapshot, version: usize, nth: u32) -> Result<Value, String> {
    let service = &services(record)[0];
    let job = checks::proof_job(service, &service.versions[version], nth, TENIR)?;
    Ok(serde_json::to_value(job).unwrap())
}

/// The words of each rule that refuses. A rule that does not evaluate
/// refuses, as the policy fails closed.
fn refusals(policy: &Value, operation: &str, job: &Value) -> Vec<String> {
    let rules = policy["spec"]["validations"].as_array().unwrap();
    rules
        .iter()
        .filter(|rule| !holds(&rule["expression"], operation, job))
        .map(|rule| rule["message"].as_str().unwrap().to_owned())
        .collect()
}

fn holds(expression: &Value, operation: &str, job: &Value) -> bool {
    let mut context = cel::Context::default();
    // Kubernetes' CEL has it, and this evaluator only with a feature of its own.
    context
        .add_function(
            "matches",
            |This(text): This<Arc<String>>, pattern: Arc<String>| {
                regex::Regex::new(&pattern).is_ok_and(|pattern| pattern.is_match(&text))
            },
        )
        .unwrap();
    let request = json!({
        "operation": operation,
        "userInfo": { "username": "system:serviceaccount:tenir-system:tenir-keeper" },
    });
    context.add_variable("request", request).unwrap();
    let (object, old) = match operation {
        "DELETE" => (&Value::Null, job),
        _ => (job, &Value::Null),
    };
    context.add_variable("object", object).unwrap();
    context.add_variable("oldObject", old).unwrap();
    let expression = expression.as_str().unwrap();
    let program = cel::Program::compile(expression).unwrap_or_else(|e| panic!("{expression}: {e}"));
    matches!(program.execute(&context), Ok(cel::Value::Bool(true)))
}

/// The Job as the API server holds it when the guard reads it, with what it
/// fills in itself.
fn as_stored(mut job: Value) -> Value {
    let metadata = &mut job["metadata"];
    metadata["uid"] = json!("u");
    metadata["resourceVersion"] = json!("7");
    metadata["generation"] = json!(1);
    metadata["creationTimestamp"] = json!("2026-12-26T12:00:00Z");
    metadata["managedFields"] = json!([{ "manager": "tenir" }]);
    let name = metadata["name"].clone();
    let spec = &mut job["spec"];
    spec["parallelism"] = json!(1);
    spec["completions"] = json!(1);
    spec["completionMode"] = json!("NonIndexed");
    spec["suspend"] = json!(false);
    spec["manualSelector"] = json!(false);
    spec["podReplacementPolicy"] = json!("TerminatingOrFailed");
    spec["selector"] = json!({ "matchLabels": { "batch.kubernetes.io/controller-uid": "u" } });
    let labels = &mut spec["template"]["metadata"]["labels"];
    for (key, value) in [
        ("batch.kubernetes.io/controller-uid", json!("u")),
        ("batch.kubernetes.io/job-name", name.clone()),
        ("controller-uid", json!("u")),
        ("job-name", name),
    ] {
        labels[key] = value;
    }
    let pod = &mut spec["template"]["spec"];
    pod["serviceAccount"] = pod["serviceAccountName"].clone();
    pod["dnsPolicy"] = json!("ClusterFirst");
    pod["schedulerName"] = json!("default-scheduler");
    pod["terminationGracePeriodSeconds"] = json!(30);
    pod["volumes"][0]["configMap"]["defaultMode"] = json!(420);
    let container = &mut pod["containers"][0];
    container["imagePullPolicy"] = json!("IfNotPresent");
    container["terminationMessagePath"] = json!("/dev/termination-log");
    container["terminationMessagePolicy"] = json!("File");
    job
}

#[test]
fn the_job_that_proves_a_version() {
    let record = beside(ServicePhase::Serving, ServicePhase::Proving);
    let yaml = serde_saphyr::to_string(&job(&record, 1, 3).unwrap()).unwrap();
    insta::assert_snapshot!(yaml);
}

/// Whom each phase's Job calls, for how many rounds, and with what left out.
#[test]
fn a_job_calls_the_version_that_it_names() {
    use ServicePhase::{Held, Leaving, Proving, Raised, Serving};
    let arguments = |record: &Snapshot, version: usize| -> Option<String> {
        let job = job(record, version, 1).ok()?;
        let arguments = job.pointer(&format!("{CHECK}/args")).unwrap();
        let words: Vec<&str> = arguments
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap())
            .collect();
        Some(words.join(" "))
    };
    let live = "service-proof --url http://checkout.tenir-services-shop.svc --plan /plan/plan.json --rounds 5";
    let candidate = "service-proof --url http://checkout-candidate.tenir-services-shop.svc --plan /plan/plan.json --rounds";
    let record = beside(Serving, Proving);
    assert_eq!(arguments(&record, 0).as_deref(), Some(live));
    assert_eq!(arguments(&record, 1), Some(format!("{candidate} 5")));
    // The held one runs a round of the schedule: what the other one failed.
    let record = beside(Held, Serving);
    assert_eq!(
        arguments(&record, 0),
        Some(format!("{candidate} 1 --cadence"))
    );
    for record in [beside(Serving, Raised), beside(Serving, Leaving)] {
        assert_eq!(arguments(&record, 1), None);
    }
    for nth in [0, checks::PROOFS_MAX + 1] {
        assert!(job(&beside(Serving, Proving), 1, nth).is_err());
    }
}

/// The keeper may start and delete a Job and read a log, in the team's
/// namespace alone, and that right comes after its guard.
#[test]
fn the_keeper_s_right_is_this_and_no_more() {
    let tree = rendered(&record(|_| {}));
    let role: Role = typed(&object(&tree, RIGHT, "Role"));
    assert_eq!(role.metadata.namespace.as_deref(), Some(NAMESPACE));
    assert_eq!(
        serde_json::to_value(role.rules).unwrap(),
        json!([
            { "apiGroups": ["batch"], "resources": ["jobs"], "verbs": ["create", "delete"] },
            { "apiGroups": [""], "resources": ["pods/log"], "verbs": ["get"] },
        ])
    );
    let binding: RoleBinding = typed(&object(&tree, RIGHT, "RoleBinding"));
    assert_eq!(binding.metadata.namespace.as_deref(), Some(NAMESPACE));
    assert_eq!(binding.role_ref.kind, "Role");
    assert_eq!(binding.role_ref.name, guard::ROLE);
    assert_eq!(
        serde_json::to_value(binding.subjects).unwrap(),
        json!([{ "kind": "ServiceAccount", "name": "tenir-keeper", "namespace": "tenir-system" }])
    );
    assert_eq!(objects(&tree, RIGHT).len(), 2);
    let waves = |path: &str| -> Vec<u32> {
        let wave = |o: &Value| {
            let wave = &o["metadata"]["annotations"]["argocd.argoproj.io/sync-wave"];
            wave.as_str().unwrap().parse().unwrap()
        };
        objects(&tree, path).iter().map(wave).collect()
    };
    let namespace = waves(&GUARD.replace("guard", "namespace"));
    assert!(namespace.iter().max() < waves(GUARD).iter().min());
    assert!(waves(GUARD).iter().max() < waves(RIGHT).iter().min());

    // Nobody else has a right there: the two accounts are in no binding.
    for (path, bytes) in &tree.files {
        let path = path.to_string();
        if path.contains("/tenir-services-") || path.contains("/lab/services/") {
            let text = std::str::from_utf8(bytes).unwrap();
            for object in serde_saphyr::from_multiple::<Value>(text).unwrap() {
                let kind = object["kind"].as_str().unwrap();
                assert!(path == RIGHT || !kind.contains("Role"), "{path}: {kind}");
            }
        }
    }
}

#[test]
fn the_guard_judges_every_job_of_the_keeper_s_there() {
    let tree = rendered(&record(|_| {}));
    let policy: ValidatingAdmissionPolicy =
        typed(&object(&tree, GUARD, "ValidatingAdmissionPolicy"));
    let name = guard::name(&Name::new("shop").unwrap());
    assert_eq!(policy.metadata.name.as_deref(), Some(name.as_str()));
    let spec = serde_json::to_value(policy.spec.unwrap()).unwrap();
    assert_eq!(spec["failurePolicy"], "Fail");
    assert_eq!(
        spec["matchConstraints"],
        json!({
            "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": NAMESPACE } },
            "resourceRules": [{
                "apiGroups": ["batch"],
                "apiVersions": ["*"],
                "operations": ["CREATE", "UPDATE", "DELETE"],
                "resources": ["jobs"],
            }],
        })
    );
    assert_eq!(
        spec["matchConditions"],
        json!([{
            "name": "the-keeper",
            "expression": "request.userInfo.username == 'system:serviceaccount:tenir-system:tenir-keeper'",
        }])
    );
    let binding: ValidatingAdmissionPolicyBinding =
        typed(&object(&tree, GUARD, "ValidatingAdmissionPolicyBinding"));
    assert_eq!(binding.spec.policy_name, name);
    assert_eq!(binding.spec.validation_actions, ["Deny"]);
    assert_eq!(objects(&tree, GUARD).len(), 2);
}

/// The guard admits each proof of a version that the record places, as it is
/// written and as the API server fills it in, under any number.
#[test]
fn the_guard_admits_the_proof_of_a_placed_version() {
    use ServicePhase::{Held, Proving, Serving};
    let none = Vec::<String>::new();
    for (record, versions) in [
        (record(|_| {}), 1),
        (beside(Serving, Proving), 2),
        (beside(Held, Serving), 2),
    ] {
        let policy = policy(&record);
        for version in 0..versions {
            for nth in [1, 10, checks::PROOFS_MAX] {
                let job = job(&record, version, nth).unwrap();
                assert_eq!(refusals(&policy, "CREATE", &job), none);
                let stored = as_stored(job);
                assert_eq!(refusals(&policy, "CREATE", &stored), none);
                assert_eq!(refusals(&policy, "UPDATE", &stored), none);
                assert_eq!(refusals(&policy, "DELETE", &stored), none);
            }
        }
    }
}

/// And none of a version whose phase, scenarios or copies leave nothing to
/// prove, nor one that was right before the record moved.
#[test]
fn the_guard_admits_no_proof_that_the_record_does_not_ask_for() {
    use ServicePhase::{Held, Leaving, Proving, Raised, Serving};
    let was = job(&beside(Serving, Proving), 1, 1).unwrap();
    for record in [
        record(|_| {}),
        beside(Serving, Raised),
        beside(Serving, Leaving),
        // It serves now, and its proof is at another address.
        beside(Held, Serving),
    ] {
        let said = refusals(&policy(&record), "CREATE", &was);
        assert_eq!(said.len(), 1, "{said:#?}");
        assert!(said[0].starts_with(VERSION_RULE), "{said:#?}");
    }
    let live = job(&record(|_| {}), 0, 1).unwrap();
    for edit in [
        (|p| p.services[0].versions[0].promise.scenarios.clear()) as fn(&mut Platform),
        // What it promises changed: a round of the old promise is not asked for.
        |p| {
            p.services[0].versions[0].promise.scenarios.pop_last();
        },
        |p| {
            p.services[0].versions.clear();
            p.services[0].leaving = true;
        },
    ] {
        let said = refusals(&policy(&record(edit)), "CREATE", &live);
        assert_eq!(said.len(), 1, "{said:#?}");
        assert!(said[0].starts_with(VERSION_RULE), "{said:#?}");
    }
}

/// Changes one field of a Job, by its place. Null takes it away.
fn changed(job: &Value, at: &str, value: Value) -> Value {
    let mut bad = job.clone();
    let (parent, field) = at.rsplit_once('/').unwrap();
    let field = field.replace("~1", "/");
    let parent = bad.pointer_mut(parent).unwrap_or_else(|| panic!("no {at}"));
    match parent {
        Value::Array(items) => match field.parse::<usize>().unwrap() {
            i if i < items.len() => items[i] = value,
            _ => items.push(value),
        },
        _ if value.is_null() => {
            parent.as_object_mut().unwrap().remove(&field);
        }
        _ => parent[&field] = value,
    }
    bad
}

const VERSION_RULE: &str = "the keeper's Job in tenir-services-shop checks a version";
const ACCOUNT_RULE: &str = "the keeper's Job in tenir-services-shop runs as tenir-scenario";
const CONTAINER_RULE: &str = "the keeper's Job in tenir-services-shop runs one container";
const USER_RULE: &str = "the keeper's Job in tenir-services-shop runs as user 10001";
const ONCE_RULE: &str = "the keeper's Job in tenir-services-shop runs one pod, once";
const POD_RULE: &str = "the keeper's Job in tenir-services-shop runs on any node";
const VOLUME_RULE: &str = "the keeper's Job in tenir-services-shop mounts";
const LABELS_RULE: &str = "the keeper's Job in tenir-services-shop and its pod carry";

/// Anything else that the right to create a Job would let the keeper run is
/// refused, by the rule that speaks of it.
#[test]
#[allow(clippy::too_many_lines)]
fn the_guard_refuses_every_other_job() {
    let placed = beside(ServicePhase::Serving, ServicePhase::Proving);
    let policy = policy(&placed);
    let good = as_stored(job(&placed, 1, 2).unwrap());
    let other = as_stored(job(&placed, 0, 2).unwrap());
    let at = |rest: &str| format!("{POD}/{rest}");
    let check = |rest: &str| format!("{CHECK}/{rest}");
    let label = |of: &str, label: &str| format!("{of}/labels/tenir.dev~1{label}");
    let (own, pod) = ("/metadata", "/spec/template/metadata");
    let busybox = json!({ "name": "x", "image": "docker.io/library/busybox" });
    let secret = json!({ "name": "KEY", "valueFrom": { "secretKeyRef": { "name": "shop-stripe", "key": "token" } } });
    let of_other = |at: &str| other.pointer(at).unwrap().clone();
    let wrong: Vec<(String, Value, &str)> = vec![
        // The name, whom it calls, and by what it judges.
        ("/metadata/name".into(), json!("mine"), VERSION_RULE),
        (
            "/metadata/name".into(),
            of_other("/metadata/name"),
            VERSION_RULE,
        ),
        (
            "/metadata/name".into(),
            json!("checkout-proof-1"),
            VERSION_RULE,
        ),
        (check("args/0"), json!("keeper"), VERSION_RULE),
        (
            check("args/2"),
            json!("http://checkout.tenir-services-shop.svc"),
            VERSION_RULE,
        ),
        (
            check("args/2"),
            json!("http://169.254.169.254"),
            VERSION_RULE,
        ),
        (check("args/4"), json!("/etc/passwd"), VERSION_RULE),
        (check("args/6"), json!("100"), VERSION_RULE),
        (check("args/7"), json!("--cadence"), VERSION_RULE),
        (check("args"), Value::Null, VERSION_RULE),
        (
            at("volumes/0/configMap/name"),
            of_other(&at("volumes/0/configMap/name")),
            VERSION_RULE,
        ),
        (
            at("volumes/0/configMap/name"),
            json!("kube-root-ca.crt"),
            VERSION_RULE,
        ),
        (
            "/spec/activeDeadlineSeconds".into(),
            json!(86_400),
            VERSION_RULE,
        ),
        // The account and its token.
        (at("serviceAccountName"), json!("service"), ACCOUNT_RULE),
        (at("serviceAccountName"), json!("default"), ACCOUNT_RULE),
        (at("serviceAccount"), json!("default"), ACCOUNT_RULE),
        (
            at("automountServiceAccountToken"),
            json!(true),
            ACCOUNT_RULE,
        ),
        (
            at("automountServiceAccountToken"),
            Value::Null,
            ACCOUNT_RULE,
        ),
        // The container.
        (
            check("image"),
            json!("docker.io/library/busybox"),
            CONTAINER_RULE,
        ),
        (
            check("image"),
            json!("ghcr.io/tenir-dev/tenir:0.9.0"),
            CONTAINER_RULE,
        ),
        (check("name"), json!("other"), CONTAINER_RULE),
        (check("command"), json!(["/bin/sh"]), CONTAINER_RULE),
        (check("workingDir"), json!("/tmp"), CONTAINER_RULE),
        (check("env"), json!([secret]), CONTAINER_RULE),
        (
            check("env"),
            json!([{ "name": "LD_PRELOAD", "value": "x" }]),
            CONTAINER_RULE,
        ),
        (
            check("envFrom"),
            json!([{ "secretRef": { "name": "shop-stripe" } }]),
            CONTAINER_RULE,
        ),
        (
            check("lifecycle"),
            json!({ "postStart": { "exec": { "command": ["x"] } } }),
            CONTAINER_RULE,
        ),
        (
            check("livenessProbe"),
            json!({ "exec": { "command": ["x"] } }),
            CONTAINER_RULE,
        ),
        (
            check("ports"),
            json!([{ "containerPort": 80, "hostPort": 80 }]),
            CONTAINER_RULE,
        ),
        (check("restartPolicy"), json!("Always"), CONTAINER_RULE),
        (check("resources"), Value::Null, CONTAINER_RULE),
        (check("resources/requests/cpu"), json!("4"), CONTAINER_RULE),
        (
            check("resources/requests/nvidia.com~1gpu"),
            json!("1"),
            CONTAINER_RULE,
        ),
        (
            check("resources/limits/memory"),
            json!("4Gi"),
            CONTAINER_RULE,
        ),
        (at("containers/1"), busybox.clone(), CONTAINER_RULE),
        // What it may do on its node.
        (check("securityContext"), Value::Null, USER_RULE),
        (check("securityContext/privileged"), json!(true), USER_RULE),
        (
            check("securityContext/allowPrivilegeEscalation"),
            json!(true),
            USER_RULE,
        ),
        (
            check("securityContext/readOnlyRootFilesystem"),
            json!(false),
            USER_RULE,
        ),
        (
            check("securityContext/capabilities/add"),
            json!(["NET_ADMIN"]),
            USER_RULE,
        ),
        (
            check("securityContext/capabilities/drop"),
            json!([]),
            USER_RULE,
        ),
        (check("securityContext/runAsUser"), json!(0), USER_RULE),
        (
            check("securityContext/procMount"),
            json!("Unmasked"),
            USER_RULE,
        ),
        (at("securityContext/runAsUser"), json!(0), USER_RULE),
        (at("securityContext/runAsNonRoot"), json!(false), USER_RULE),
        (
            at("securityContext/seccompProfile/type"),
            json!("Unconfined"),
            USER_RULE,
        ),
        (
            at("securityContext/sysctls"),
            json!([{ "name": "x", "value": "1" }]),
            USER_RULE,
        ),
        // Once.
        (at("activeDeadlineSeconds"), json!(86_400), ONCE_RULE),
        (at("activeDeadlineSeconds"), Value::Null, ONCE_RULE),
        ("/spec/scheduling".into(), json!({ "x": 1 }), ONCE_RULE),
        (at("restartPolicy"), json!("OnFailure"), ONCE_RULE),
        ("/spec/backoffLimit".into(), json!(6), ONCE_RULE),
        ("/spec/backoffLimit".into(), Value::Null, ONCE_RULE),
        ("/spec/parallelism".into(), json!(50), ONCE_RULE),
        ("/spec/completions".into(), json!(50), ONCE_RULE),
        ("/spec/completionMode".into(), json!("Indexed"), ONCE_RULE),
        ("/spec/manualSelector".into(), json!(true), ONCE_RULE),
        ("/spec/suspend".into(), json!(true), ONCE_RULE),
        ("/spec/managedBy".into(), json!("example.com/x"), ONCE_RULE),
        (
            "/spec/podFailurePolicy".into(),
            json!({ "rules": [] }),
            ONCE_RULE,
        ),
        ("/spec/ttlSecondsAfterFinished".into(), json!(0), ONCE_RULE),
        // The pod.
        (at("workloadRef"), json!({ "name": "x" }), POD_RULE),
        (at("evictionResponders"), json!([{ "name": "x" }]), POD_RULE),
        (at("initContainers"), json!([busybox]), POD_RULE),
        (at("ephemeralContainers"), json!([busybox]), POD_RULE),
        (at("nodeName"), json!("control-plane"), POD_RULE),
        (at("nodeSelector"), json!({ "a": "b" }), POD_RULE),
        (
            at("tolerations"),
            json!([{ "operator": "Exists" }]),
            POD_RULE,
        ),
        (at("hostNetwork"), json!(true), POD_RULE),
        (at("hostPID"), json!(true), POD_RULE),
        (at("hostIPC"), json!(true), POD_RULE),
        (at("hostUsers"), json!(true), POD_RULE),
        (at("shareProcessNamespace"), json!(true), POD_RULE),
        (
            at("imagePullSecrets"),
            json!([{ "name": "shop-registry" }]),
            POD_RULE,
        ),
        (
            at("priorityClassName"),
            json!("system-node-critical"),
            POD_RULE,
        ),
        (at("runtimeClassName"), json!("runc"), POD_RULE),
        (
            at("hostAliases"),
            json!([{ "ip": "1.1.1.1", "hostnames": ["x"] }]),
            POD_RULE,
        ),
        (
            at("dnsConfig"),
            json!({ "nameservers": ["1.1.1.1"] }),
            POD_RULE,
        ),
        (at("dnsPolicy"), json!("Default"), POD_RULE),
        (at("schedulerName"), json!("mine"), POD_RULE),
        (at("terminationGracePeriodSeconds"), json!(86_400), POD_RULE),
        // What it mounts.
        (
            at("volumes/1"),
            json!({ "name": "s", "secret": { "secretName": "shop-stripe" } }),
            VOLUME_RULE,
        ),
        (
            at("volumes/1"),
            json!({ "name": "h", "hostPath": { "path": "/" } }),
            VOLUME_RULE,
        ),
        (at("volumes/0/name"), json!("other"), VOLUME_RULE),
        (
            at("volumes/0/configMap/items"),
            json!([{ "key": "a", "path": "plan.json" }]),
            VOLUME_RULE,
        ),
        (
            check("volumeMounts/1"),
            json!({ "name": "plan", "mountPath": "/x" }),
            VOLUME_RULE,
        ),
        (
            check("volumeMounts/0/mountPath"),
            json!("/usr"),
            VOLUME_RULE,
        ),
        (check("volumeMounts/0/readOnly"), json!(false), VOLUME_RULE),
        (check("volumeMounts/0/subPath"), json!("x"), VOLUME_RULE),
        // The labels by which callers are let in and rounds are counted, and
        // what Argo CD and Kubernetes act on.
        (label(own, "service"), json!("cart"), LABELS_RULE),
        (label(pod, "service"), json!("cart"), LABELS_RULE),
        (label(pod, "checks"), json!("cart"), LABELS_RULE),
        (
            label(pod, "version"),
            of_other(&label(own, "version")),
            LABELS_RULE,
        ),
        (label(pod, "promise"), json!("00000000"), LABELS_RULE),
        (label(own, "job"), json!("service-check"), LABELS_RULE),
        (label(pod, "job"), Value::Null, LABELS_RULE),
        (label(own, "team"), json!("billing"), LABELS_RULE),
        (
            format!("{own}/labels/app.kubernetes.io~1instance"),
            json!("tenir-services"),
            LABELS_RULE,
        ),
        (
            format!("{own}/annotations"),
            json!({ "argocd.argoproj.io/hook": "PreSync" }),
            LABELS_RULE,
        ),
        (
            format!("{pod}/annotations"),
            json!({ "container.apparmor.security.beta.kubernetes.io/check": "unconfined" }),
            LABELS_RULE,
        ),
        (
            format!("{own}/finalizers"),
            json!(["example.com/x"]),
            LABELS_RULE,
        ),
        (
            format!("{own}/ownerReferences"),
            json!([{ "kind": "CronJob" }]),
            LABELS_RULE,
        ),
        // Each of the two alone, so that what one label says the other rules
        // out too.
        (
            label(own, "version"),
            of_other(&label(own, "version")),
            VERSION_RULE,
        ),
        (label(own, "promise"), json!("00000000"), VERSION_RULE),
        (label(own, "checks"), json!("cart"), VERSION_RULE),
    ];
    for (at, value, rule) in wrong {
        let bad = changed(&good, &at, value.clone());
        assert_ne!(bad, good, "{at}");
        for operation in ["CREATE", "UPDATE"] {
            let said = refusals(&policy, operation, &bad);
            assert!(
                said.iter().any(|words| words.starts_with(rule)),
                "{operation} {at} = {value}: {said:#?}"
            );
        }
    }
    // A Job of one version with another's address or promise is neither's.
    for at in [check("args"), at("volumes")] {
        let mixed = changed(&good, &at, of_other(&at));
        assert!(!refusals(&policy, "CREATE", &mixed).is_empty(), "{at}");
    }
}

/// A round of the schedule stays, passed or failed: the keeper cannot take one
/// away, nor make one look like its own.
#[test]
fn the_guard_lets_the_keeper_delete_its_own_jobs_alone() {
    let placed = record(|_| {});
    let policy = policy(&placed);
    let tree = rendered(&placed);
    let checks = "platform/lab/services/shop/checkout/checks.yaml";
    let schedule = object(&tree, checks, "CronJob");
    let template = &schedule["spec"]["jobTemplate"];
    let round = json!({
        "metadata": {
            "name": "checkout-check-29445870",
            "labels": template["metadata"]["labels"],
            "ownerReferences": [{ "kind": "CronJob", "name": "checkout-check" }],
        },
        "spec": template["spec"],
    });
    let refused = |job: &Value| {
        let said = refusals(&policy, "DELETE", job);
        said.len() == 1 && said[0].contains("no round of the schedule")
    };
    assert!(refused(&round));
    let relabelled = changed(
        &round,
        "/metadata/labels/tenir.dev~1job",
        json!("service-proof"),
    );
    assert!(refused(&relabelled));
    assert!(!refusals(&policy, "UPDATE", &relabelled).is_empty());
    assert!(!refusals(&policy, "CREATE", &round).is_empty());
    assert!(refused(&json!({ "metadata": { "name": "somebody-s" } })));
    assert!(refusals(&policy, "DELETE", &job(&placed, 0, 1).unwrap()).is_empty());
}

/// Twenty services of one team, each with a version that serves and one that
/// is being proven: 1,280 of the 10,000,000 that a request may cost, by the
/// evaluator of the API server of Kubernetes 1.34 and 1.37.
#[test]
fn the_guard_of_twenty_services_stays_small() {
    let many = record(|platform| {
        let mut one = platform.services.remove(0);
        let mut next = one.versions[0].clone();
        next.settings.insert("NEW".into(), "1".into());
        next.phase = ServicePhase::Proving;
        one.versions.push(next);
        for n in 0..20 {
            let mut service = one.clone();
            service.workload =
                WorkloadRef::parse(&format!("shop/a-service-with-a-long-name-{n}")).unwrap();
            platform.services.push(service);
        }
    });
    let policy = policy(&many);
    let rules = policy["spec"]["validations"].as_array().unwrap();
    let longest = rules
        .iter()
        .map(|r| r["expression"].as_str().unwrap().len())
        .max();
    // The API server compiles an expression of at most 100,000 characters.
    assert!(longest < Some(20_000), "{longest:?}");
    // It compiles a list only when it knows that all of it has one type, which
    // the evaluator of these tests does not ask.
    let first = rules[0]["expression"].as_str().unwrap();
    let (_, compared) = first.split_once("([").unwrap();
    let (compared, _) = compared.split_once("] + ").unwrap();
    assert!(
        compared.split(", ").all(|one| one.starts_with("string(")),
        "{compared}"
    );
    let last = &services(&many)[19];
    let job = checks::proof_job(last, &last.versions[1], 1, TENIR).unwrap();
    let job = as_stored(serde_json::to_value(job).unwrap());
    assert_eq!(refusals(&policy, "CREATE", &job), Vec::<String>::new());
}
