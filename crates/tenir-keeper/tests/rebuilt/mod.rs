// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A cluster that was built again from its record: the record says that a
//! version runs, and the volume that its server reads is empty.

use tenir_keeper::model::fetch::{Failed as NotFetched, Kind as Because, Progress};
use tenir_packs::render::door::tenir_image;
use tenir_packs::render::model_fetch::{Fetch, fetch_job};

use super::*;

const FETCH: &str = "answers-fetch-9c925d64d727";

/// The server's pod has waited `seconds` for its files, or has no node yet.
fn waits(name: &str, seconds: Option<i64>) -> Shown {
    let status = match seconds {
        None => json!({ "phase": "Pending" }),
        Some(seconds) => {
            let since = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(seconds);
            let since = since.round(jiff::Unit::Second).unwrap().to_string();
            json!({
                "phase": "Pending",
                "conditions": [{ "type": "PodScheduled", "status": "True" }],
                "initContainerStatuses": [{
                    "name": "wait-for-checkpoint", "image": "x", "imageID": "x", "ready": false,
                    "restartCount": 0, "state": { "running": { "startedAt": since } },
                }],
            })
        }
    };
    let pod = json!({
        "metadata": {
            "name": format!("{name}-kserve-0"), "namespace": "tenir-models-growth",
            "labels": { "app.kubernetes.io/name": name, "kserve.io/component": "workload" },
        },
        "spec": { "nodeName": "gpu-1", "containers": [] },
        "status": status,
    });
    let mut shown = Shown {
        kserve: Some(Vec::new()),
        ..Shown::default()
    };
    shown.there.pods = vec![serde_json::from_value(pod).unwrap()];
    shown
}

impl OnLab {
    /// The fetch has a pod in this state, whose log says `log`.
    fn fetches(&self, phase: &str, log: &str) {
        let mut there = self.has();
        there.pods.retain(|p| p["metadata"]["name"] != "fetch-0");
        there.pods.push(json!({
            "metadata": { "name": "fetch-0", "labels": {
                "job-name": FETCH, "tenir.dev/job": "model-fetch", "tenir.dev/model": "answers",
            } },
            "spec": { "nodeName": "node-a", "containers": [] },
            "status": { "phase": phase },
        }));
        there.logs.insert("fetch-0".into(), log.into());
    }

    fn fetch_is(&self, status: Value) {
        let mut there = self.has();
        let job = &mut there.fetches.as_mut().unwrap()[0];
        assert_eq!(job["metadata"]["name"], FETCH);
        job["status"] = status;
    }

    /// When each fetch on the cluster was started.
    fn fetched(&self) -> Vec<Value> {
        let there = self.has();
        let jobs = there.fetches.iter().flatten();
        jobs.map(|j| j["metadata"]["uid"].clone()).collect()
    }
}

/// A version that serves by the record and finds its volume empty never reads
/// as one that answers. Its files are fetched again, by one Job whatever the
/// keeper does meanwhile. Nothing is proven anew, nobody is asked, and no
/// change is opened.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_that_serves_gets_its_files_again() {
    let mut serving = Serving::new().await;
    let version = serving.numbers.says().version.clone();
    let name = format!("answers-{version}");
    let proofs = serving.world.on.started();
    let on = serving.world.on.clone();
    on.has().fetches = Some(Vec::new());
    on.has().fetch_runs = true;
    let mut said = Vec::new();
    let mut says = async |world: &World, of: &'static str| {
        let (_, view) = world.view("answers").await;
        let view = view.unwrap();
        assert_eq!(view.state, WorkloadState::Unmet, "{of}: {view:?}");
        said.push(format!("# {of}\n{}", shown(&view)));
    };

    on.has().away = Some(waits(&name, Some(10)));
    says(&serving.world, "its server has just begun to wait").await;
    assert!(on.fetched().is_empty(), "a server that finds them does too");

    on.has().away = Some(waits(&name, Some(120)));
    says(&serving.world, "it has waited for two minutes").await;
    assert_eq!(on.fetched().len(), 1);

    let there = Progress {
        there: 3_000_000_000,
        total: 16_400_000_000,
    };
    on.fetches("Running", &there.line());
    let first = on.fetched();
    says(&serving.world, "they come").await;
    serving.world.starts_again();
    on.has().away = Some(waits(&name, Some(7_200)));
    says(&serving.world, "they still come after two hours").await;
    assert_eq!(on.fetched(), first, "the same Job goes on");

    let why = NotFetched {
        kind: Because::TokenRefused,
        why: "Hugging Face does not accept the token".into(),
    };
    on.fetches("Failed", &why.line());
    let now = jiff::Timestamp::now().round(jiff::Unit::Second).unwrap();
    on.fetch_is(json!({ "conditions": [{
        "type": "Failed", "status": "True", "reason": "PodFailurePolicy",
        "lastTransitionTime": now.to_string(),
    }] }));
    says(&serving.world, "somebody has to mend something").await;

    on.fetches("Succeeded", "");
    on.fetch_is(json!({ "succeeded": 1, "completionTime": now.to_string() }));
    says(&serving.world, "they are there").await;
    assert_eq!(on.fetched(), first);

    // Somebody emptied the volume once more.
    let before = now - jiff::SignedDuration::from_mins(20);
    on.fetch_is(json!({ "succeeded": 1, "completionTime": before.to_string() }));
    for _ in 0..2 {
        serving.world.says().await;
    }
    assert_eq!(on.fetched().len(), 1);
    assert_ne!(on.fetched(), first, "that Job brings nothing any more");

    on.has().pods.clear();
    on.has().away = None;
    let back = serving.looks().await;
    assert_eq!(back.state, WorkloadState::Kept, "{back:?}");
    serving.asks_nobody().await;
    assert!(on.fetched().is_empty(), "its Job goes");
    assert_eq!(on.started(), proofs, "nothing is proven anew");
    insta::assert_snapshot!(said.join("\n\n").replace(&version, "<version>"));
}

/// The Job that `REBUILD.md` has a person start is left to its end, also by a
/// keeper that comes back before the server has a node.
#[tokio::test(flavor = "multi_thread")]
async fn the_fetch_that_a_person_started_goes_on() {
    let serving = Serving::new().await;
    let record = serving.world.main().await;
    let model = serving.world.placed("answers").await.unwrap();
    let job = fetch_job(&Fetch {
        model: &model,
        version: &model.versions[0],
        charter: &record.charters[&lab()],
        tenir_image: &tenir_image(&record.platforms[&lab()], &packs()),
        signs_in: false,
    });
    let mut job = serde_json::to_value(job.unwrap()).unwrap();
    job["metadata"]["uid"] = json!("a person's");
    let on = &serving.world.on;
    on.has().fetches = Some(vec![job]);
    let name = format!("answers-{}", model.versions[0].id);
    for waited in [None, Some(10), Some(600)] {
        on.has().away = Some(waits(&name, waited));
        let said = serving.view().await.because;
        assert!(said.contains("nobody gets an answer now"), "{said}");
        assert!(said.contains("fetches them again"), "{said}");
        assert_eq!(on.fetched(), ["a person's"]);
    }
}

/// So it is for a version that was being proven when its volume went. Its
/// server is not taken down for what a fetch brings back, and its team is not
/// asked about it.
#[tokio::test(flavor = "multi_thread")]
async fn a_version_on_trial_waits_for_its_files_again() {
    let world = World::of(&alone());
    let version = world.placed("answers").await.unwrap().versions[0]
        .id
        .clone();
    world.on.has().fetches = Some(Vec::new());
    world.on.has().fetch_runs = true;
    world.on.has().away = Some(waits(&format!("answers-{version}"), Some(7_200)));
    let said = world.says().await;
    insta::assert_snapshot!(said);
    world.on.fetches("Running", "");
    world.goes_on_alone(3).await;
    assert_eq!(world.on.fetched().len(), 1);
    assert!(!world.is_stopped().await);
    assert!(world.open().await.is_empty());
    assert!(world.decisions().await.is_empty());
}
