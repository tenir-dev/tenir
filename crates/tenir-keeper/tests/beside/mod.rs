// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A model that serves gets another version: it is tried beside the one that
//! serves, and the callers move to it once it is proven, or it goes again. The
//! gate judges every change as in a build that serves models.

mod held;

use super::*;

mod scale;

const NEXT: &str = "hf://Qwen/Qwen3-8B:1111111111111111111111111111111111111111";
const OTHER: &str = "hf://Qwen/Qwen3-8B:2222222222222222222222222222222222222222";

/// The file of `answers`, which may hold `gpus` of the H100s.
fn file(source: &str, gpus: u32) -> String {
    model("answers", CHAT)
        .replace(SHOP, source)
        .replace("nvidia-h100-80gb: 1", &format!("nvidia-h100-80gb: {gpus}"))
}

/// Where the keeper is and what it has said, one line for each new one.
struct Way {
    world: World,
    said: Vec<String>,
    /// The files of the version that serves, as they were when it did alone.
    older: (String, Files),
    opened: Vec<String>,
    /// A change waits for a person, which the gate here shows as refused.
    waits: bool,
}

/// The files of version `id` of `answers`, as `record` has them.
fn files_of(record: &Snapshot, id: &str) -> Files {
    let start = format!("platform/lab/models/growth/answers/{id}-");
    let files = record.files.iter();
    let files = files.filter(|(path, _)| path.starts_with(&start));
    files
        .map(|(path, bytes)| (path.clone(), Some(bytes.clone())))
        .collect()
}

impl Way {
    /// `answers` serves, proven, on `copies`, and its file lets it hold `gpus`.
    /// Its charter gives growth `share` of them.
    async fn of(copies: u32, gpus: u32, share: u32) -> Self {
        Self::with(CHAT, None, copies, gpus, share).await
    }

    /// The same, with its files in a volume of `size`.
    async fn with_a_volume_of(size: &str, copies: u32, gpus: u32, share: u32) -> Self {
        Self::with(CHAT, Some(size), copies, gpus, share).await
    }

    async fn with(classes: &str, size: Option<&str>, copies: u32, gpus: u32, share: u32) -> Self {
        Self::begins((None, false), classes, size, copies, (gpus, share)).await
    }

    /// The same, where Prometheus has how many `calls` a server had at a time
    /// in its proof.
    async fn proven(calls: Option<f64>, copies: u32, gpus: u32, share: u32) -> Self {
        Self::begins((calls, false), CHAT, None, copies, (gpus, share)).await
    }

    /// The same, where no load that the proof sends is too much for one copy.
    async fn bearing_all(calls: f64, gpus: u32) -> Self {
        Self::begins((Some(calls), true), CHAT, None, 1, (gpus, gpus)).await
    }

    async fn begins(
        (calls, bears_all): (Option<f64>, bool),
        classes: &str,
        size: Option<&str>,
        copies: u32,
        (gpus, share): (u32, u32),
    ) -> Self {
        let edit = |charter: String| {
            charter.replace(
                "growth: { cpu: \"1\", memory: 2Gi, atOnce: 1, gpus: { nvidia-h100-80gb: 2",
                &format!("growth: {{ cpu: \"1\", memory: 2Gi, atOnce: 1, gpus: {{ nvidia-h100-80gb: {share}"),
            )
        };
        let record = record(&[("answers", CHAT)], edit);
        let asks = file(SHOP, gpus).replace(CHAT, classes);
        let record = with(&record, &text(MODEL, asks));
        let record = ready(&record);
        let mut placed = proving("answers", &record);
        placed.versions[0].replicas = 1;
        if let Some(size) = size {
            placed.volume_size = Some(size.parse().unwrap());
        }
        let world = World::of(&placing(&record, vec![placed]));
        world.on.has().fetches = Some(Vec::new());
        world.on.has().calls = calls;
        world.on.has().bears_all = bears_all;
        let mut way = Self {
            world,
            said: Vec::new(),
            older: Default::default(),
            opened: Vec::new(),
            // KEDA's pack, which comes with the number, is one that ops approve.
            waits: calls.is_some(),
        };
        way.tick().await;
        while way.world.on.runs().is_some() {
            way.world.on.measures(100);
            way.tick().await;
        }
        way.ticks(2).await;
        if copies > 1 {
            // More copies come with another change than this one.
            let mut record = way.world.main().await;
            let mut platform = record.platforms.remove(&lab()).unwrap();
            platform.models[0].versions[0].replicas = copies;
            let files = platform_files(&record, &lab(), &packs(), &platform).unwrap();
            way.world.commit(&files, "More copies");
        }
        let serves = way.placed().await;
        assert_eq!(serves.versions.len(), 1);
        assert_eq!(serves.versions[0].phase, ModelPhase::Serving);
        let id = serves.versions[0].id.clone();
        way.older = (id.clone(), files_of(&way.world.main().await, &id));
        assert!(!way.older.1.is_empty());
        way.said.clear();
        way.opened.clear();
        way
    }

    async fn placed(&self) -> PlacedModel {
        self.world.placed("answers").await.unwrap()
    }

    /// The version that is tried beside the one that serves.
    async fn tried(&self) -> Option<ModelVersion> {
        self.placed().await.tried().cloned()
    }

    /// Argo CD applies main, and the keeper makes one tick.
    async fn tick(&mut self) -> String {
        let main = self.world.main().await;
        let models = main.platforms[&lab()].models.iter();
        let applied = models.filter(|m| !m.stopped).flat_map(|m| {
            let versions = m.versions.iter();
            let versions = versions.filter(|v| v.phase != ModelPhase::Fetching);
            versions.map(move |v| format!("{}-{}", m.name, v.id))
        });
        self.world.on.has().applied = Some(applied.collect());
        let (_, says) = self.world.tick("answers").await;
        if self.said.last() != Some(&says) {
            self.said.push(says.clone());
        }
        for change in self.world.open().await {
            if let Gate::Failed { summary } = &change.gate {
                assert!(self.waits, "the gate refuses {}: {summary}", change.title);
            }
            let title = change.title;
            if !self.opened.contains(&title) {
                self.opened.push(title);
            }
        }
        self.holds().await;
        self.hears().await;
        says
    }

    /// Whatever this tick asked Prometheus is answered before the next one, so
    /// that no text hangs on which answer came first.
    async fn hears(&self) {
        let began = std::time::Instant::now();
        while self.world.keeper.placing.is_asking() {
            assert!(began.elapsed() < Duration::from_secs(60), "no answer");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn ticks(&mut self, n: usize) {
        for _ in 0..n {
            self.tick().await;
        }
    }

    /// What is true on main after every tick: somebody answers each call, and
    /// nothing of the version that did is touched before it goes.
    async fn holds(&self) {
        let main = self.world.main().await;
        let Some(model) = main.platforms[&lab()].models.first() else {
            return;
        };
        if model.answers() {
            let weights: u32 = model.versions.iter().map(|v| v.weight).sum();
            assert_eq!(weights, 100, "{model:#?}");
            assert!(model.versions.len() <= 2);
        }
        let (id, files) = &self.older;
        if model.versions.iter().any(|v| v.id == *id) {
            assert!(
                files_of(&main, id) == *files,
                "the older version was touched"
            );
        }
    }

    /// The keeper stops, and starts again with nothing in its memory.
    fn starts_again(&mut self) {
        self.starts_again_with_a_hold();
        self.world.keeper.holds_for = Duration::ZERO;
    }

    /// The same, and it holds the version before for as long as Tenir does.
    fn starts_again_with_a_hold(&mut self) {
        self.world.starts_again();
        self.world.keeper.ends_answers_within = Duration::ZERO;
    }

    /// Ticks, with the keeper started again before each, and every Job of a
    /// proof measured at `kept`, until `done` or for too long.
    async fn until(&mut self, kept: u64, done: impl Fn(&PlacedModel) -> bool) {
        for _ in 0..40 {
            if done(&self.placed().await) {
                return;
            }
            self.starts_again();
            self.tick().await;
            if self.world.on.runs().is_some() {
                self.world.on.measures(kept);
            }
        }
        panic!("it never got there: {:#?}", self.said);
    }

    fn commit(&self, file: String) {
        self.world.commit(&text(MODEL, file), "Another file");
    }

    /// Ops give growth two GPUs in place of one, with all that this changes.
    async fn gives_more(&self) {
        let main = self.world.main().await;
        let charter = String::from_utf8(main.files[CHARTER].clone()).unwrap();
        let one = "gpus: { nvidia-h100-80gb: 1";
        assert!(charter.contains(one));
        let charter = text(CHARTER, charter.replace(one, "gpus: { nvidia-h100-80gb: 2"));
        let after = with(&main, &charter);
        let platform = &after.platforms[&lab()];
        let mut files = platform_files(&after, &lab(), &packs(), platform).unwrap();
        files.extend(charter);
        self.world.commit(&files, "A larger share");
    }

    async fn asked(&self, kind: &str) -> Vec<(String, Decision)> {
        let all = self.world.decisions().await.into_iter();
        all.filter(|(id, _)| id.starts_with(&format!("{kind}-")))
            .collect()
    }

    /// All that was said, with the versions by their names here.
    fn told(&self, newer: &str) -> String {
        let said = self.said.join("\n\n");
        let opened = self.opened.join("\n");
        let all = format!("{said}\n\n# Pull requests\n{opened}");
        let all = all.replace(&self.older.0, "<older>");
        timeless(&steady(&all.replace(newer, "<newer>")))
    }
}

/// The whole way, with the keeper started again before every tick: another
/// version is fetched, started and proven beside the one that serves, takes
/// its callers over, and the older one goes.
#[tokio::test(flavor = "multi_thread")]
async fn another_version_takes_over_from_the_one_that_serves() {
    let mut way = Way::of(1, 2, 2).await;
    let older = way.placed().await;
    way.commit(file(NEXT, 2));
    way.until(100, |m| m.tried().is_some()).await;
    let newer = way.tried().await.unwrap();
    assert_eq!((newer.phase, newer.weight), (ModelPhase::Fetching, 0));
    assert_eq!(way.placed().await.versions[0], older.versions[0]);
    way.until(100, |m| m.versions[0].phase == ModelPhase::Leaving)
        .await;
    // The older one has the time to end its answers, counted by one keeper.
    way.world.starts_again();
    way.ticks(3).await;
    assert_eq!(way.placed().await.versions.len(), 2);
    way.until(100, |m| m.versions.len() == 1).await;
    way.ticks(2).await;

    let after = way.placed().await;
    let of = |v: &ModelVersion| (v.id.clone(), v.phase, v.weight);
    assert_eq!(
        of(&after.versions[0]),
        (newer.id.clone(), ModelPhase::Serving, 100)
    );
    assert_eq!(
        (after.callers, after.classes),
        (older.callers, older.classes)
    );
    assert!(files_of(&way.world.main().await, &older.versions[0].id).is_empty());
    assert!(way.world.open().await.is_empty());
    assert!(way.world.decisions().await.is_empty());
    assert_eq!(way.world.proofs().await.len(), 2);
    assert_eq!(
        way.world.on.started().len(),
        2,
        "no part of a proof ran twice"
    );
    insta::assert_snapshot!(way.told(&newer.id));
}

/// A model on more copies: the newer version gets one after the other, and
/// takes as many calls as those that are ready carry.
#[tokio::test(flavor = "multi_thread")]
async fn the_callers_follow_the_copies_that_are_ready() {
    let mut way = Way::of(3, 6, 6).await;
    way.commit(file(NEXT, 6));
    way.until(100, |m| m.versions.len() == 2 && m.tried().is_none())
        .await;
    let mut steps = Vec::new();
    let of = |m: &PlacedModel| {
        let of = |v: &ModelVersion| (v.replicas, v.weight);
        m.versions.iter().map(of).collect::<Vec<_>>()
    };
    steps.push(of(&way.placed().await));
    // A copy that is not ready holds the next step up.
    let newer = way.placed().await.versions[1].id.clone();
    way.until(100, |m| m.versions[1].replicas == 2).await;
    let mut starting = Shown {
        kserve: Some(Vec::new()),
        ..Shown::default()
    };
    let name = format!("answers-{newer}");
    let router = tenir_packs::render::model_door::router_of(&name);
    starting.there.pods = vec![up(&name), up(&router)];
    way.world.on.has().fails = [(name, starting)].into();
    way.ticks(3).await;
    steps.push(of(&way.placed().await));
    way.world.on.has().fails.clear();
    while way.placed().await.versions.len() == 2 {
        way.starts_again();
        way.tick().await;
        let now = of(&way.placed().await);
        if steps.last() != Some(&now) {
            steps.push(now);
        }
    }
    assert_eq!(
        steps,
        [
            vec![(3, 67), (1, 33)],
            vec![(3, 67), (2, 33)],
            vec![(3, 34), (2, 66)],
            vec![(3, 34), (3, 66)],
            vec![(3, 0), (3, 100)],
            vec![(3, 100)],
        ]
    );
    insta::assert_snapshot!(way.told(&newer));
}

/// A version that misses goes with its GPUs, and its team is asked once. What
/// serves stays. Another try is another proof, and a file that is put back
/// ends the question.
#[tokio::test(flavor = "multi_thread")]
async fn a_version_that_misses_goes_and_what_serves_stays() {
    let mut way = Way::of(1, 2, 2).await;
    let older = way.placed().await;
    let stricter = file(NEXT, 2).replace("ttft: 1s", "ttft: 900ms");
    way.commit(stricter);
    way.until(91, |m| m.tried().is_some()).await;
    let newer = way.tried().await.unwrap();
    assert!(
        newer.classes.is_some(),
        "it is held to what the file promises"
    );
    way.until(91, |m| m.tried().is_none()).await;
    assert_eq!(way.placed().await, older, "nothing of it moved");
    let asked = way.asked("proof").await;
    let [(id, question)] = &asked[..] else {
        panic!("one question: {asked:#?}");
    };
    assert_eq!(question.owner.to_string(), "team growth");
    for _ in 0..3 {
        way.starts_again();
        way.tick().await;
    }
    assert_eq!(way.placed().await, older, "it is not tried again by itself");
    assert_eq!(way.asked("proof").await.len(), 1);
    way.said.push(question.question.clone());
    for option in &question.options {
        let said = format!("{}: {} {}", option.id, option.summary, option.cost);
        way.said.push(said);
    }
    way.said.push(question.fallback.clone());

    way.world.answers(id, "retry").await;
    way.until(91, |m| m.tried().is_some()).await;
    assert_eq!(way.tried().await.unwrap().id, newer.id);
    way.until(91, |m| m.tried().is_none()).await;
    let asked = way.asked("proof").await;
    assert_eq!(asked.len(), 2);
    way.world.answers(&asked[1].0, "leave").await;
    way.ticks(2).await;
    assert_eq!(way.placed().await, older);
    insta::assert_snapshot!(way.told(&newer.id));
}

/// A question that no file asks about any more is taken back.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_is_put_back_ends_the_question() {
    let mut way = Way::of(1, 2, 2).await;
    let older = way.placed().await;
    way.commit(file(NEXT, 2));
    way.until(91, |m| m.tried().is_some()).await;
    way.until(91, |m| m.tried().is_none()).await;
    way.commit(file(SHOP, 2));
    for _ in 0..3 {
        way.starts_again();
        way.tick().await;
    }
    let asked = way.asked("proof").await;
    assert_eq!(asked.len(), 1);
    assert!(asked[0].1.withdrawn.is_some());
    assert_eq!(way.placed().await, older);
    assert!(way.world.open().await.is_empty());
}

/// A proof without a result is the same to its team: the version goes, and what
/// serves stays.
#[tokio::test(flavor = "multi_thread")]
async fn a_version_that_could_not_be_measured_goes() {
    let mut way = Way::of(1, 2, 2).await;
    let older = way.placed().await;
    way.commit(file(NEXT, 2));
    way.until(100, |m| {
        m.tried().is_some_and(|v| v.phase == ModelPhase::Proving)
    })
    .await;
    let newer = way.tried().await.unwrap();
    way.said.clear();
    for _ in 0..12 {
        way.starts_again();
        way.tick().await;
        if way.world.on.runs().is_some() {
            way.world
                .on
                .fails(Kind::Late, "the load generator was held up");
        }
    }
    assert_eq!(way.placed().await, older);
    let asked = way.asked("proof").await;
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].1.owner.to_string(), "team growth");
    insta::assert_snapshot!(way.told(&newer.id));
}

/// So is a server that does not come up.
#[tokio::test(flavor = "multi_thread")]
async fn a_version_whose_server_does_not_come_up_goes() {
    let mut way = Way::of(1, 2, 2).await;
    let older = way.placed().await;
    way.commit(file(NEXT, 2));
    way.until(100, |m| m.tried().is_some()).await;
    let newer = way.tried().await.unwrap();
    let name = format!("answers-{}", newer.id);
    let pod = json!({
        "metadata": {
            "name": format!("{name}-kserve-5d9f-x7x2p"), "namespace": "tenir-models-growth",
            "labels": { "app.kubernetes.io/name": name, "kserve.io/component": "workload" },
        },
        "status": {
            "phase": "Running",
            "conditions": [{ "type": "PodScheduled", "status": "True" }],
            "containerStatuses": [{
                "name": "main", "image": "x", "imageID": "", "ready": false, "started": false,
                "restartCount": 2,
                "state": { "waiting": { "reason": "CrashLoopBackOff" } },
                "lastState": { "terminated": {
                    "exitCode": 1, "reason": "Error", "startedAt": minute(1), "finishedAt": minute(2),
                } },
            }],
        },
    });
    let mut shown = Shown {
        kserve: Some(vec![json!({
            "type": "MainWorkloadReady", "status": "False",
            "reason": "MinimumReplicasUnavailable",
            "message": "Deployment does not have minimum availability.",
        })]),
        log: Some("(EngineCore pid=271) ERROR 12-24 11:12:13 [core.py:1330] torch.OutOfMemoryError: CUDA out of memory. Tried to allocate 594.00 MiB. GPU 0 has a total capacity of 79.11 GiB of which 465.00 MiB is free.\n(APIServer pid=1) RuntimeError: Engine core initialization failed. See root cause above. Failed core proc(s): {'EngineCore': 1}\n".into()),
        ..Shown::default()
    };
    shown.there.pods = vec![serde_json::from_value(pod).unwrap()];
    way.world.on.has().fails = [(name, shown)].into();
    way.said.clear();
    for _ in 0..8 {
        way.starts_again();
        way.tick().await;
    }
    assert_eq!(way.placed().await, older);
    let asked = way.asked("start").await;
    let [(id, question)] = &asked[..] else {
        panic!("one question: {asked:#?}");
    };
    assert_eq!(question.owner.to_string(), "team growth");
    way.world.on.has().fails.clear();
    way.world.answers(id, "leave").await;
    way.ticks(2).await;
    assert_eq!(way.placed().await, older);
    insta::assert_snapshot!(way.told(&newer.id));
}

/// A file that changes again while a version is tried: the next one takes its
/// place, with what the last proof cost written down. One that is put back
/// takes the version away.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_changes_again_has_the_next_version_tried() {
    let mut way = Way::of(1, 2, 2).await;
    let older = way.placed().await;
    way.commit(file(NEXT, 2));
    way.until(100, |m| {
        m.tried().is_some_and(|v| v.phase == ModelPhase::Proving)
    })
    .await;
    let first = way.tried().await.unwrap();
    way.ticks(2).await;
    assert!(way.world.on.runs().is_some(), "its proof runs");
    way.said.clear();
    way.commit(file(OTHER, 2));
    for _ in 0..6 {
        way.starts_again();
        way.tick().await;
    }
    let second = way.tried().await.unwrap();
    assert_ne!(first.id, second.id);
    assert_eq!(way.placed().await.versions.len(), 2);

    way.commit(file(SHOP, 2));
    for _ in 0..6 {
        way.starts_again();
        way.tick().await;
    }
    assert_eq!(way.placed().await, older);
    assert!(way.world.on.runs().is_none(), "no part of a proof is left");
    assert!(way.world.open().await.is_empty());
    let said = way.told(&first.id).replace(&second.id, "<third>");
    insta::assert_snapshot!(said);
}

/// A model that is retired while another version is tried goes whole.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_that_is_retired_meanwhile_goes_with_both_versions() {
    let mut way = Way::of(1, 2, 2).await;
    way.commit(file(NEXT, 2));
    way.until(100, |m| {
        m.tried().is_some_and(|v| v.phase == ModelPhase::Proving)
    })
    .await;
    way.ticks(2).await;
    assert!(way.world.on.runs().is_some(), "its proof runs");
    let gone = Files::from([(MODEL.to_owned(), None)]);
    way.world.commit(&gone, "Retire it");
    for _ in 0..6 {
        way.starts_again();
        way.world.tick("answers").await;
    }
    assert!(way.world.placed("answers").await.is_none());
    assert!(way.world.on.runs().is_none());
    // What the models ran on goes after the last of them.
    let open = way.world.open().await;
    let of_it = |p: &String| p.contains("answers");
    assert!(!open.iter().any(|c| c.paths.iter().any(of_it)), "{open:#?}");
    let retired = &way.world.main().await.platforms[&lab()].retired_models;
    assert_eq!(retired.len(), 1);
}

/// Another change of the platform waits for a person, and the callers of this
/// model move on beside it.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_that_waits_for_a_person_holds_no_switch_up() {
    let mut way = Way::of(1, 2, 3).await;
    way.world.hold("models/growth/ranking/", Gate::Pending);
    let ranking = "workloads/growth/ranking/workload.yaml";
    way.world
        .commit(&text(ranking, model("ranking", CHAT)), "Another model");
    way.ticks(2).await;
    let waits = way.world.open().await;
    assert_eq!(waits.len(), 1);
    way.commit(file(NEXT, 2));
    way.until(100, |m| m.versions[0].phase == ModelPhase::Leaving)
        .await;
    way.until(100, |m| m.versions.len() == 1).await;
    let open = way.world.open().await;
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].change, waits[0].change);
}

/// The share has no GPU for both versions: ops are asked once, and what serves
/// goes on. Once there is room, the version is tried.
#[tokio::test(flavor = "multi_thread")]
async fn ops_are_asked_once_for_the_gpus_of_another_version() {
    let mut way = Way::of(1, 1, 1).await;
    let older = way.placed().await;
    way.commit(file(NEXT, 1));
    for _ in 0..4 {
        way.starts_again();
        way.tick().await;
    }
    assert_eq!(way.placed().await, older);
    let asked = way.asked("gpus").await;
    let [(id, question)] = &asked[..] else {
        panic!("one question: {asked:#?}");
    };
    assert_eq!(question.owner.to_string(), "ops");
    way.said.push(question.question.clone());
    for option in &question.options {
        let said = format!("{}: {} {}", option.id, option.summary, option.cost);
        way.said.push(said);
    }
    way.said.push(question.fallback.clone());
    way.world.answers(id, "allocate").await;
    way.ticks(1).await;
    way.gives_more().await;
    way.ticks(1).await;
    assert_eq!(way.placed().await, older);
    way.commit(file(NEXT, 2));
    way.until(100, |m| m.tried().is_some()).await;
    let newer = way.tried().await.unwrap();
    assert_eq!(way.asked("gpus").await.len(), 1);
    insta::assert_snapshot!(way.told(&newer.id));
}

/// Another promise for the settings that serve is no other version: nothing
/// moves, and the status says so. Another caller comes in meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn another_promise_alone_moves_nothing() {
    let mut way = Way::of(1, 2, 2).await;
    let older = way.placed().await;
    way.commit(
        file(SHOP, 2)
            .replace("99%", "90%")
            .replace("helpdesk/web", "helpdesk/chat"),
    );
    for _ in 0..4 {
        way.starts_again();
        way.tick().await;
    }
    let now = way.placed().await;
    assert_eq!(
        (&now.versions, &now.classes),
        (&older.versions, &older.classes)
    );
    assert_ne!(now.callers, older.callers);
    assert!(way.world.open().await.is_empty());
    insta::assert_snapshot!(way.told("none"));
}

/// A file that names another GPU in place of the one of what serves: the new
/// version runs on that one, and the other is held until the end.
#[tokio::test(flavor = "multi_thread")]
async fn a_version_on_another_gpu_takes_over() {
    let mut way = Way::of(1, 1, 1).await;
    way.commit(file(SHOP, 1).replace("nvidia-h100-80gb: 1", "nvidia-l4: 1"));
    way.until(100, |m| m.tried().is_some()).await;
    let gpus = |m: &PlacedModel| {
        let kinds = m.versions.iter().map(|v| v.gpu.kind.to_string());
        kinds.collect::<Vec<_>>()
    };
    let both = ["nvidia-h100-80gb", "nvidia-l4"];
    assert_eq!(gpus(&way.placed().await), both);
    way.until(100, |m| m.versions.len() == 1).await;
    assert_eq!(gpus(&way.placed().await), both[1..]);
    assert!(way.world.decisions().await.is_empty());
}

/// A pod that answers, of the server or the router `called` so.
fn up(called: &str) -> Pod {
    let pod = json!({
        "metadata": {
            "name": format!("{called}-5d9f-x7x2p"), "namespace": "tenir-models-growth",
            "labels": { "app.kubernetes.io/name": called, "kserve.io/component": "workload" },
        },
        "status": {
            "phase": "Running",
            "conditions": [{ "type": "Ready", "status": "True" }],
        },
    });
    serde_json::from_value(pod).unwrap()
}

/// The files on main that the door in front of the models, the router of
/// version `id` of `answers` and its server run by.
fn runs_by(record: &Snapshot, id: &str) -> String {
    let files = record.files.iter();
    let of = |path: &str| {
        path.starts_with("platform/lab/models/")
            && (path.contains(id) || !path.contains("/growth/answers/"))
    };
    let files = files.filter(|(path, _)| of(path));
    files
        .map(|(path, bytes)| format!("# {path}\n{}\n", String::from_utf8_lossy(bytes)))
        .collect()
}

/// A new version comes with classes of its own. The callers get them with the
/// last of the calls, and the door and the router have them then.
#[tokio::test(flavor = "multi_thread")]
async fn a_version_with_other_classes_takes_over_with_them() {
    let mut way = Way::of(2, 4, 4).await;
    let older = way.placed().await;
    let names = |classes: &[tenir_record::traffic::PlacedClass]| -> Vec<String> {
        classes.iter().map(|c| c.name.to_string()).collect()
    };
    way.commit(file(NEXT, 4).replace(CHAT, &format!("{CHAT}{BATCH}")));
    way.until(100, |m| m.versions.len() == 2 && m.tried().is_none())
        .await;
    let half = way.placed().await;
    assert_eq!(names(&half.classes), ["chat"], "still what they had");
    let newer = half.versions[1].clone();
    assert_eq!(names(half.classes_for(&newer)), ["chat", "batch"]);
    way.until(100, |m| m.versions.len() == 1).await;
    way.ticks(2).await;
    let after = way.placed().await;
    assert_eq!(names(&after.classes), ["chat", "batch"]);
    assert_eq!(after.versions[0].id, newer.id);
    assert_eq!(after.versions[0].classes, None);
    assert_eq!(after.versions[0].replicas, older.versions[0].replicas);
    let runs = runs_by(&way.world.main().await, &newer.id);
    let has = |text: &str| runs.lines().any(|line| line.contains(text));
    assert!(has("batch"), "{runs}");
    assert!(way.world.open().await.is_empty());
}

/// The older version has its minutes from when the door sends it nothing new,
/// and not from when that was merged.
#[tokio::test(flavor = "multi_thread")]
async fn the_time_to_end_answers_begins_at_the_door() {
    let mut way = Way::of(1, 2, 2).await;
    way.commit(file(NEXT, 2));
    way.until(100, |m| m.versions[0].phase == ModelPhase::Leaving)
        .await;
    let minutes = Duration::from_secs(3);
    way.world.starts_again();
    way.world.keeper.ends_answers_within = minutes;
    way.world.keeper.holds_for = Duration::ZERO;
    way.world.door_lags(true);
    let says = way.tick().await;
    assert!(says.contains("once every pod of the door"), "{says}");
    tokio::time::sleep(minutes).await;
    way.tick().await;
    way.world.door_lags(false);
    let says = way.tick().await;
    assert!(
        says.contains("minutes after the door sent it the last one"),
        "{says}"
    );
    assert_eq!(way.placed().await.versions.len(), 2);
    assert!(way.world.open().await.is_empty());
    tokio::time::sleep(minutes).await;
    way.ticks(2).await;
    assert_eq!(way.placed().await.versions.len(), 1);
}

/// The files of both versions need more room than the volume has: ops approve
/// that it grows, and the version comes.
#[tokio::test(flavor = "multi_thread")]
async fn a_volume_grows_for_another_version() {
    let mut way = Way::with_a_volume_of("100Gi", 1, 2, 2).await;
    way.commit(file(NEXT, 2));
    way.waits = true;
    way.ticks(2).await;
    let open = way.world.open().await;
    let [change] = &open[..] else {
        panic!("one change: {open:#?}");
    };
    let Gate::Failed { summary } = &change.gate else {
        panic!("ops approve it: {change:#?}");
    };
    assert!(summary.contains("ops"), "{summary}");
    assert!(!summary.contains("raise its volumeSize"), "{summary}");
    way.world
        .keeper
        .host
        .approve(&change.change, "avery")
        .unwrap();
    way.waits = false;
    way.until(100, |m| m.tried().is_some()).await;
    let size = way.placed().await.volume_size.unwrap();
    assert_eq!(size.to_string(), "160Gi");
    way.until(100, |m| m.versions.len() == 1).await;
}

/// The file goes on to a version that Tenir cannot try: the one that is tried
/// now gives its GPUs back, and the status says why.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_goes_on_to_what_cannot_be_tried_drops_the_version() {
    let mut way = Way::of(1, 2, 2).await;
    let older = way.placed().await;
    way.commit(file(NEXT, 2));
    way.until(100, |m| m.tried().is_some()).await;
    let first = way.tried().await.unwrap();
    way.said.clear();
    way.opened.clear();
    way.commit(file(OTHER, 2).replace("prompt: 2000", "prompt: 200000"));
    for _ in 0..4 {
        way.starts_again();
        way.tick().await;
    }
    assert_eq!(way.placed().await, older);
    assert!(way.world.open().await.is_empty());
    insta::assert_snapshot!(way.told(&first.id));
}

/// A version is proven for the classes that it came with. When its file asks
/// for others, it goes, and is tried and proven anew for those.
#[tokio::test(flavor = "multi_thread")]
async fn a_version_that_is_held_to_other_promises_is_tried_anew() {
    let mut way = Way::of(1, 2, 2).await;
    way.commit(file(NEXT, 2));
    way.until(100, |m| {
        m.tried().is_some_and(|v| v.phase == ModelPhase::Proving)
    })
    .await;
    let first = way.tried().await.unwrap();
    assert_eq!(first.classes, None);
    way.ticks(2).await;
    assert!(way.world.on.runs().is_some(), "its proof runs");
    way.said.clear();
    way.opened.clear();
    way.commit(file(NEXT, 2).replace("ttft: 1s", "ttft: 2s"));
    way.until(100, |m| m.tried().is_none()).await;
    let proofs = way.world.proofs().await;
    let given_up = "is given up without a verdict: its file holds the new version to other classes or promises by now";
    let why = |(_, said): &(String, String)| said.contains(given_up);
    assert!(proofs.iter().any(why), "{proofs:#?}");
    way.until(100, |m| m.tried().is_some()).await;
    let again = way.tried().await.unwrap();
    assert_eq!(again.id, first.id);
    assert!(again.classes.is_some());
    way.until(100, |m| m.versions.len() == 1).await;
    let after = way.placed().await;
    assert_eq!(
        (&after.classes, &after.versions[0].id),
        (&again.classes.unwrap(), &first.id)
    );
    insta::assert_snapshot!(way.told(&first.id));
}

/// One change of the file names another caller and another version. The caller
/// comes in first and the version after it, each in a change that passes.
#[tokio::test(flavor = "multi_thread")]
async fn another_caller_and_another_version_in_one_file() {
    let mut way = Way::of(1, 2, 2).await;
    let older = way.placed().await;
    way.commit(file(NEXT, 2).replace("helpdesk/web", "helpdesk/chat"));
    way.until(100, |m| m.tried().is_some()).await;
    let newer = way.tried().await.unwrap();
    assert_ne!(way.placed().await.callers, older.callers);
    way.until(100, |m| m.versions.len() == 1).await;
    assert_eq!(way.opened.len(), 5, "{:#?}", way.opened);
    assert!(way.opened[1].contains(&newer.id), "{:#?}", way.opened);
}

/// Ops close the change that lets another caller in, and the version that the
/// same file asks for comes all the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_caller_that_ops_decline_keeps_no_version_out() {
    let mut way = Way::of(1, 2, 2).await;
    let older = way.placed().await;
    way.commit(file(NEXT, 2).replace("helpdesk/web", "helpdesk/chat"));
    way.tick().await;
    let open = way.world.open().await;
    let [change] = &open[..] else {
        panic!("one change: {open:#?}");
    };
    assert!(
        change.title.starts_with("Follow the callers"),
        "{change:#?}"
    );
    way.world.keeper.host.close(&change.change).unwrap();
    way.until(100, |m| m.tried().is_some()).await;
    way.until(100, |m| m.versions.len() == 1).await;
    let after = way.placed().await;
    assert_eq!(after.versions[0].source.to_string(), NEXT);
    assert_eq!(after.callers, older.callers);
    let says = way.tick().await;
    assert!(says.contains("was closed without a merge"), "{says}");
}

/// The file names the GPU of the version that serves with fewer than it holds,
/// and another beside it. The gate would refuse the other one, so the status
/// says what the file lacks. The copies that are too many go first.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_lets_less_than_what_serves_holds_opens_no_version() {
    let mut way = Way::of(2, 2, 2).await;
    let older = way.placed().await;
    way.commit(file(NEXT, 1).replace("nvidia-h100-80gb: 1", "nvidia-h100-80gb: 1, nvidia-l4: 2"));
    way.world.hold("platform/lab/platform.yaml", Gate::Pending);
    for _ in 0..3 {
        way.starts_again();
        way.tick().await;
    }
    assert_eq!(way.placed().await, older);
    insta::assert_snapshot!(way.told("none"));
    way.world.lets_go();
    way.older = ("no-such-version".to_owned(), Files::new());
    way.until(100, |m| m.versions[0].replicas == 1).await;
    assert_eq!(way.placed().await.versions.len(), 1);
}

/// The team lowers its file while a version is tried, and while the callers
/// move: no change is opened that the gate refuses, and the status says what
/// goes on once.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_is_lowered_midway_is_followed() {
    let mut way = Way::of(2, 4, 4).await;
    let older = way.placed().await;
    way.commit(file(NEXT, 4));
    way.until(100, |m| m.tried().is_some()).await;
    let newer = way.tried().await.unwrap();
    way.said.clear();
    way.opened.clear();
    // One copy of it still fits, and it goes on being tried.
    way.commit(file(NEXT, 3));
    for _ in 0..3 {
        way.starts_again();
        way.tick().await;
    }
    assert_eq!(way.tried().await.unwrap().id, newer.id);
    // Now none does. What serves stays, on as many copies as its GPUs give.
    way.commit(file(NEXT, 2));
    let had = std::mem::take(&mut way.older);
    way.until(100, |m| m.tried().is_none()).await;
    let alone = way.placed().await.versions;
    assert_eq!(alone[0].id, older.versions[0].id);
    way.commit(file(NEXT, 4));
    way.until(100, |m| m.versions.len() == 2 && m.tried().is_none())
        .await;
    way.commit(file(NEXT, 3));
    way.opened.clear();
    for _ in 0..3 {
        way.starts_again();
        way.tick().await;
    }
    assert_eq!(way.placed().await.versions[1].replicas, 1);
    assert!(way.opened.is_empty(), "{:#?}", way.opened);
    let says = way.said.last().unwrap().clone();
    way.commit(file(NEXT, 4));
    way.until(100, |m| m.versions.len() == 1).await;
    way.said = vec![says];
    way.older.0 = had.0;
    insta::assert_snapshot!(way.told(&newer.id));
}

/// Ops give the team less while a version is tried. The cluster lets no copy run
/// beyond the share, whatever the file allows: the callers stay where they are
/// until ops give it back, and the status says so.
#[tokio::test(flavor = "multi_thread")]
async fn a_charter_that_is_cut_midway_holds_the_callers() {
    let mut way = Way::of(2, 4, 4).await;
    way.commit(file(NEXT, 4));
    way.until(100, |m| {
        m.tried().is_some_and(|v| v.phase == ModelPhase::Proving)
    })
    .await;
    way.world
        .charters("nvidia-h100-80gb: 4", "nvidia-h100-80gb: 3")
        .await;
    for _ in 0..6 {
        way.starts_again();
        way.tick().await;
        if way.world.on.runs().is_some() {
            way.world.on.measures(100);
        }
    }
    let says = way.tick().await;
    assert!(way.tried().await.is_some(), "{says}");
    let gives = "ops raise `nvidia-h100-80gb` of growth to 4 in `charter/lab.yaml`";
    assert!(says.contains(gives), "{says}");
    way.world
        .charters("nvidia-h100-80gb: 3", "nvidia-h100-80gb: 4")
        .await;
    way.until(100, |m| m.versions.len() == 1).await;
    let after = way.placed().await;
    assert_eq!(
        (
            after.versions[0].source.to_string(),
            after.versions[0].replicas
        ),
        (NEXT.to_owned(), 2)
    );
}
