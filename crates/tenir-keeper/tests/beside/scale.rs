// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The copies of a model follow its callers. KEDA is played here: it keeps as
//! many copies as the callers need between the two numbers of the model's file,
//! as long as that file is on main, and it lets go of them one tick late.

use tenir_keeper::model::scale::{Copies, Scaler, Stopped};

use super::*;

/// What one copy held at a time in the proof, and 80% of that.
const HELD: f64 = 40.0;
const CALLS: u32 = 32;

struct Lab {
    way: Way,
    /// How many copies the callers need.
    needs: u32,
    stopped: Option<Stopped>,
    /// Every pair of numbers that main had, with whether KEDA counts.
    numbers: Vec<(Vec<u32>, bool)>,
}

fn name_of(model: &PlacedModel, version: &ModelVersion) -> String {
    format!("{}-{}", model.name, version.id)
}

impl Lab {
    /// `answers` serves, its proof measured what a copy holds, and its file and
    /// its team's share have `gpus`.
    async fn of(gpus: u32) -> Self {
        let mut way = Way::proven(Some(HELD), None, 1, gpus, gpus).await;
        // The numbers of the version that serves are what changes here.
        way.older = ("no-such-version".to_owned(), Files::new());
        Self {
            way,
            needs: 1,
            stopped: None,
            numbers: Vec::new(),
        }
    }

    /// The same once its copies follow its callers.
    async fn following(gpus: u32) -> Self {
        let mut lab = Self::of(gpus).await;
        lab.until("its copies follow", |m| m.scaling.is_some())
            .await;
        lab.ticks(3).await;
        lab.way.said.clear();
        lab.way.opened.clear();
        lab.numbers.clear();
        lab
    }

    /// The cluster does what main says, and what KEDA does.
    async fn applies(&mut self) {
        let main = self.way.world.main().await;
        let mut next = BTreeMap::new();
        for model in &main.platforms[&lab()].models {
            // The callers of two versions are never KEDA's to count.
            let both = model.versions.iter().filter(|v| !v.phase.on_trial());
            let both = both.count() > 1;
            for version in &model.versions {
                if version.phase == ModelPhase::Fetching || model.stopped {
                    continue;
                }
                let name = name_of(model, version);
                let had = self.way.world.on.has().copies.get(&name).cloned();
                let had = had.unwrap_or_default();
                assert!(
                    !both || had.scaler.is_none(),
                    "KEDA counts while the callers move"
                );
                let scales = model.scales(version);
                let runs = had.asked.unwrap_or(1);
                let asked = match scales {
                    // It changes nothing while it gets no number.
                    Some(_) if self.stopped.is_some() => runs,
                    Some(scaling) => self.needs.clamp(scaling.least, version.replicas),
                    // Until what scales it is gone, it is still KEDA's.
                    None if had.scaler.is_some() => runs,
                    None => version.replicas,
                };
                let scaler = scales.map(|_| Scaler {
                    stopped: self.stopped.clone(),
                });
                let copies = Copies {
                    asked: Some(asked),
                    ready: asked,
                    scaler,
                };
                next.insert(name, copies);
            }
        }
        self.way.world.on.has().copies = next;
    }

    async fn tick(&mut self) -> String {
        self.applies().await;
        let says = self.way.tick().await;
        // What ops approve, they approve here.
        for change in self.way.world.open().await {
            if matches!(change.gate, Gate::Failed { .. }) {
                let host = &self.way.world.keeper.host;
                host.approve(&change.change, "avery").unwrap();
            }
        }
        if let Some(model) = self.way.world.placed("answers").await {
            let copies = model.versions.iter().map(|v| v.replicas).collect();
            let now = (copies, model.scaling.is_some());
            if self.numbers.last() != Some(&now) {
                self.numbers.push(now);
            }
        }
        says
    }

    /// Ticks, with nothing left in the keeper's memory.
    async fn ticks(&mut self, n: usize) -> String {
        let mut says = String::new();
        for _ in 0..n {
            self.way.starts_again();
            says = self.tick().await;
        }
        says
    }

    /// The same until `done`, with every Job of a proof measured as kept.
    async fn until(&mut self, what: &str, done: impl Fn(&PlacedModel) -> bool) {
        for _ in 0..60 {
            if done(&self.way.placed().await) {
                return;
            }
            self.ticks(1).await;
            // The packs of the platform follow each other within one keeper.
            self.tick().await;
            if self.way.world.on.runs().is_some() {
                self.way.world.on.measures(100);
            }
        }
        let open = self.way.world.open().await;
        panic!(
            "{what}: it never got there: {:#?}\n{open:#?}",
            self.way.said
        );
    }

    async fn has_keda(&self) -> bool {
        let main = self.way.world.main().await;
        let components = &main.platforms[&lab()].components;
        components.iter().any(|c| c.name.as_str() == "keda")
    }

    async fn scaler_file(&self) -> Option<String> {
        let path = "platform/lab/models/growth/answers/scaler.yaml";
        let main = self.way.world.main().await;
        let file = main.files.get(path)?;
        Some(String::from_utf8(file.clone()).unwrap())
    }

    /// The question to ops about what scales it, if there is one.
    async fn asked(&self) -> Vec<(String, Decision)> {
        self.way.asked("scaling").await
    }
}

fn since(minutes: i64) -> Option<Stopped> {
    let ago = jiff::SignedDuration::from_mins(minutes);
    Some(Stopped {
        since: Timestamp::from_jiff(now().as_jiff() - ago),
        why: "KEDA gets no number of its calls from Prometheus".to_owned(),
        words: "prometheus query returned empty result".to_owned(),
    })
}

/// KEDA comes once there is something for it to do, and the model's copies
/// follow its callers from then on. Another number of them is no change of the
/// record.
#[tokio::test(flavor = "multi_thread")]
async fn the_copies_follow_the_callers_once_it_was_measured_what_one_holds() {
    let mut lab = Lab::of(4).await;
    lab.until("its copies follow", |m| m.scaling.is_some())
        .await;
    assert!(lab.has_keda().await);
    let placed = lab.way.placed().await;
    let scaling = placed.scaling.as_ref().unwrap();
    assert_eq!((scaling.least, scaling.calls_per_copy), (2, CALLS));
    assert_eq!(placed.versions[0].replicas, 3, "one copy is kept free");
    lab.ticks(3).await;
    let head = lab.way.world.keeper.host.head().await.unwrap();
    lab.needs = 3;
    let more = lab.ticks(2).await;
    assert!(
        more.contains("3 copies serve now, between 2 and 3"),
        "{more}"
    );
    lab.needs = 1;
    let fewer = lab.ticks(2).await;
    assert!(
        fewer.contains("2 copies serve now, between 2 and 3"),
        "{fewer}"
    );
    assert_eq!(lab.way.world.keeper.host.head().await.unwrap(), head);
    assert!(lab.way.world.open().await.is_empty());
    let (_, view) = lab.way.world.view("answers").await;
    let card = view.unwrap().card.into_iter();
    let copies: Vec<_> = card.filter(|line| line.label == "copies").collect();
    assert_eq!(copies.len(), 1, "{copies:#?}");
    lab.way.said.push(copies[0].value.clone());
    insta::assert_snapshot!(lab.way.told("<none>"));
}

/// Without room for more copies than the least there is nothing to follow, and
/// no KEDA.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_without_room_has_a_number_that_stays_and_no_keda() {
    for (gpus, copies) in [(1, 1), (2, 1), (3, 2)] {
        let mut lab = Lab::of(gpus).await;
        lab.ticks(8).await;
        let placed = lab.way.placed().await;
        assert_eq!(placed.versions[0].replicas, copies, "with {gpus} GPUs");
        assert_eq!(placed.scaling, None);
        assert!(!lab.has_keda().await, "with {gpus} GPUs");
        assert!(lab.way.world.open().await.is_empty());
    }
}

/// A proof of before that did not measure what one copy holds: the number stays
/// and the status says why. No trigger is made up.
#[tokio::test(flavor = "multi_thread")]
async fn a_proof_without_that_number_scales_nothing() {
    let mut lab = Lab {
        way: Way::proven(None, None, 1, 4, 4).await,
        needs: 3,
        stopped: None,
        numbers: Vec::new(),
    };
    lab.way.waits = true;
    lab.way.older = ("no-such-version".to_owned(), Files::new());
    let says = lab.ticks(8).await;
    assert!(says.contains("its proof did not measure"), "{says}");
    let placed = lab.way.placed().await;
    assert_eq!((placed.versions[0].replicas, placed.scaling), (2, None));
    assert!(!lab.has_keda().await);
    assert_eq!(lab.scaler_file().await, None);
}

/// The team's file gives it fewer GPUs while more copies serve.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_shrinks_takes_the_copies_that_are_too_many() {
    let mut lab = Lab::following(6).await;
    lab.needs = 5;
    lab.ticks(2).await;
    lab.way.commit(file(SHOP, 4));
    lab.until("at most three", |m| m.versions[0].replicas == 3)
        .await;
    assert!(lab.way.placed().await.scaling.is_some());
    lab.way.commit(file(SHOP, 3));
    lab.until("two that stay", |m| m.scaling.is_none()).await;
    assert_eq!(lab.way.placed().await.versions[0].replicas, 2);
    assert_eq!(lab.scaler_file().await, None);
    lab.ticks(4).await;
    assert!(lab.way.world.open().await.is_empty());
    let numbers = [(vec![5], true), (vec![3], true), (vec![2], false)];
    assert_eq!(lab.numbers, numbers);
}

/// Another version beside one that is scaled, with the keeper started again
/// before every other tick: KEDA counts until the callers move, never while
/// they do ([`Lab::applies`] looks), and again after that.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_version_takes_over_while_nothing_scales_either() {
    let mut lab = Lab::following(4).await;
    lab.way.commit(file(NEXT, 4));
    lab.until("the newer one is tried", |m| m.tried().is_some())
        .await;
    let (older, newer) = {
        let placed = lab.way.placed().await;
        assert!(placed.scaling.is_some(), "KEDA counts meanwhile");
        (placed.versions[0].id.clone(), placed.versions[1].id.clone())
    };
    lab.until("it serves alone, scaled", |m| {
        m.versions.len() == 1 && m.versions[0].id == newer && m.scaling.is_some()
    })
    .await;
    lab.ticks(3).await;
    let placed = lab.way.placed().await;
    let scaling = placed.scaling.as_ref().unwrap();
    assert_eq!((scaling.least, scaling.calls_per_copy), (2, CALLS));
    assert_eq!(placed.versions[0].replicas, 3);
    assert!(lab.way.world.open().await.is_empty());
    assert!(lab.asked().await.is_empty());
    lab.way.older.0 = older;
    let numbers = format!("{:?}", lab.numbers);
    lab.way.said.push(numbers);
    insta::assert_snapshot!(lab.way.told(&newer));
}

/// More copies serve than both versions have GPUs for: the callers stay until
/// fewer are enough, and KEDA counts on.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_version_waits_while_its_callers_need_every_copy() {
    let mut lab = Lab::following(4).await;
    lab.needs = 3;
    lab.way.commit(file(NEXT, 4));
    lab.until("it is proven", |m| {
        m.tried().is_some_and(|v| v.phase == ModelPhase::Proving)
    })
    .await;
    for _ in 0..8 {
        lab.ticks(1).await;
        if lab.way.world.on.runs().is_some() {
            lab.way.world.on.measures(100);
        }
    }
    let says = lab.ticks(2).await;
    assert!(
        says.contains("once 2 copies are enough for its calls: 3 copies serve now"),
        "{says}"
    );
    let placed = lab.way.placed().await;
    assert!(placed.scaling.is_some());
    assert!(placed.tried().is_some());
    lab.needs = 2;
    lab.until("the callers moved", |m| m.versions.len() == 1)
        .await;
}

/// A model that is retired while more copies than the least serve: its number
/// is fixed, it goes once what scaled it is gone, and KEDA goes last.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_that_is_retired_goes_after_what_scales_it() {
    let mut lab = Lab::following(4).await;
    lab.needs = 3;
    lab.ticks(2).await;
    let gone = Files::from([(MODEL.to_owned(), None)]);
    lab.way.world.commit(&gone, "Retire it");
    lab.until("nothing scales it", |m| m.scaling.is_none())
        .await;
    assert_eq!(lab.way.placed().await.versions[0].replicas, 3);
    assert!(lab.has_keda().await);
    assert_eq!(lab.scaler_file().await, None);
    // What scaled it does not go, as when KEDA is down.
    let version = lab.way.placed().await;
    let name = name_of(&version, &version.versions[0]);
    for _ in 0..3 {
        lab.applies().await;
        let stays = |there: &mut OnIt| {
            there.copies.get_mut(&name).unwrap().scaler = Some(Scaler::default());
        };
        stays(&mut lab.way.world.on.has());
        lab.way.starts_again();
        lab.way.tick().await;
        assert!(
            lab.way.world.placed("answers").await.is_some(),
            "it goes last"
        );
    }
    for _ in 0..4 {
        lab.applies().await;
        lab.way.starts_again();
        let (_, says) = lab.way.world.tick("answers").await;
        lab.way.said.push(says);
    }
    assert!(lab.way.world.placed("answers").await.is_none());
    insta::assert_snapshot!(lab.way.told("<none>"));
}

/// KEDA gets no number: the copies stay, the status says so at once, and ops are
/// asked once after an hour. The question ends by itself.
#[tokio::test(flavor = "multi_thread")]
async fn copies_that_nothing_scales_stay_and_ops_are_asked_once() {
    let mut lab = Lab::following(4).await;
    lab.needs = 3;
    lab.ticks(2).await;
    let before = lab.way.placed().await;
    lab.stopped = since(10);
    lab.needs = 1;
    let says = lab.ticks(3).await;
    assert!(
        says.contains("3 copies serve now, and their number has not followed its callers since"),
        "{says}"
    );
    assert!(lab.asked().await.is_empty());
    lab.stopped = since(70);
    lab.ticks(4).await;
    let asked = lab.asked().await;
    let [(id, question)] = &asked[..] else {
        panic!("one question: {asked:#?}");
    };
    assert_eq!(question.owner.to_string(), "ops");
    assert!(question.is_open());
    let mut said = vec![question.question.clone(), question.fallback.clone()];
    for option in &question.options {
        said.push(format!("{}: {} {}", option.id, option.summary, option.cost));
    }
    // An answer changes nothing, and nobody asks again about this time.
    lab.way.world.answers(id, "leave").await;
    lab.ticks(3).await;
    assert_eq!(lab.asked().await.len(), 1);
    lab.stopped = None;
    lab.ticks(2).await;
    // The next time is another question, and it ends once KEDA counts again.
    lab.way.world.on.has().uncounted = true;
    lab.ticks(1).await;
    lab.way.world.on.has().uncounted = false;
    assert_eq!(lab.way.placed().await, before);
    assert!(lab.way.world.open().await.is_empty());
    let steady: Vec<String> = said.iter().map(|text| without_times(text)).collect();
    insta::assert_snapshot!(steady.join("\n\n"));
}

/// The question that nobody answered is taken back when it works again.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_about_what_scales_ends_when_it_works_again() {
    let mut lab = Lab::following(4).await;
    lab.stopped = since(70);
    lab.ticks(4).await;
    assert_eq!(lab.asked().await.len(), 1);
    // Nothing is judged by what the cluster did not say.
    lab.way.world.on.has().uncounted = true;
    lab.ticks(2).await;
    assert!(lab.asked().await[0].1.is_open());
    lab.way.world.on.has().uncounted = false;
    lab.stopped = None;
    lab.ticks(3).await;
    assert!(lab.asked().await[0].1.withdrawn.is_some());
    assert!(lab.way.world.open().await.is_empty());
}

/// What scales it is not what Tenir writes by now: it is written, and nobody is
/// asked.
#[tokio::test(flavor = "multi_thread")]
async fn what_scales_it_is_written_again() {
    let mut lab = Lab::following(4).await;
    let due = lab.scaler_file().await.unwrap();
    // It is what another Prometheus in the charter leaves on main.
    let other = due.replace("prometheus.tenir-prometheus.svc", "prometheus.old.svc");
    assert_ne!(due, other);
    let path = "platform/lab/models/growth/answers/scaler.yaml";
    lab.way.world.commit(&text(path, other), "Another address");
    lab.ticks(4).await;
    let open = lab.way.world.open().await;
    let told = format!("{:#?}\n{:#?}\n{open:#?}", lab.way.said, lab.way.opened);
    assert!(lab.scaler_file().await.unwrap() == due, "{told}");
    assert!(
        lab.way.world.decisions().await.is_empty(),
        "nobody is asked"
    );
    let title = "Write what scales growth/answers on lab again";
    assert!(
        lab.way.opened.iter().any(|t| t == title),
        "{:?}",
        lab.way.opened
    );
}

/// `text` without the times that it names.
fn without_times(text: &str) -> String {
    let words = text.split(' ').map(|word| {
        let digits = word.chars().filter(char::is_ascii_digit).count();
        if word.contains(':') && digits == 4 {
            "<time>".to_owned()
        } else if word.matches('-').count() == 2 && digits == 8 {
            "<day>".to_owned() + word.trim_start_matches(|c: char| c.is_ascii_digit() || c == '-')
        } else {
            word.to_owned()
        }
    });
    words.collect::<Vec<_>>().join(" ")
}
