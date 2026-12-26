// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

use serde_json::{Value, json};

use super::*;

const CREATED: &str = "2026-12-05T08:00:00Z";
const SINCE: &str = "2026-12-05T10:02:00Z";

fn object(ready: Option<(&str, &str)>) -> DynamicObject {
    let conditions: Vec<Value> = ready
        .into_iter()
        .map(|(status, message)| json!({"type": "Ready", "status": status, "message": message}))
        .collect();
    serde_json::from_value(json!({
        "apiVersion": "keda.sh/v1alpha1",
        "kind": "ScaledObject",
        "metadata": {"name": "answers-1", "creationTimestamp": CREATED},
        "status": {"conditions": conditions},
    }))
    .unwrap()
}

fn made(conditions: Value) -> HorizontalPodAutoscaler {
    serde_json::from_value(json!({
        "metadata": {"name": "keda-hpa-answers-1", "creationTimestamp": CREATED},
        "status": {"desiredReplicas": 2, "conditions": conditions},
    }))
    .unwrap()
}

fn time(text: &str) -> Timestamp {
    Timestamp::parse(text).unwrap()
}

#[test]
fn what_scales_a_version_says_when_it_stopped_and_why() {
    assert_eq!(Scaler::of(None, None), None);
    let works = made(json!([
        {"type": "AbleToScale", "status": "True"},
        {"type": "ScalingActive", "status": "True"},
        // At the most, which is no trouble.
        {"type": "ScalingLimited", "status": "True"},
    ]));
    let ready = object(Some(("True", "ScaledObject is defined correctly")));
    assert_eq!(
        Scaler::of(Some(&ready), Some(&works)),
        Some(Scaler { stopped: None })
    );
    // Going away: the object is gone, and what KEDA made is not yet.
    assert!(Scaler::of(None, Some(&works)).is_some());

    let fails = made(json!([
        {"type": "ScalingActive", "status": "False", "lastTransitionTime": SINCE,
         "reason": "FailedGetExternalMetric", "message": "unable to get external metric"},
    ]));
    let stopped = |object: &DynamicObject, made| Scaler::of(Some(object), made).unwrap().stopped;
    let by_kubernetes = stopped(&ready, Some(&fails)).unwrap();
    assert_eq!(by_kubernetes.since, time(SINCE));
    assert_eq!(
        by_kubernetes.why,
        "Kubernetes gets no number of its calls from KEDA"
    );
    assert_eq!(by_kubernetes.words, "unable to get external metric");
    let blind = object(Some((
        "False",
        "prometheus metrics 'prometheus' target may be lost",
    )));
    let by_keda = stopped(&blind, Some(&fails)).unwrap();
    assert_eq!(
        by_keda.why,
        "KEDA gets no number of its calls from Prometheus"
    );
    assert!(by_keda.words.contains("may be lost"));
    let nobody = stopped(&object(None), None).unwrap();
    assert_eq!(nobody.since, time(CREATED));
    assert_eq!(nobody.why, "KEDA does not take it up");
}
