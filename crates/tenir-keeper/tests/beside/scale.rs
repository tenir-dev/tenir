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
    /// How many copies the callers need, and whether Prometheus knows it.
    needs: u32,
    knows: bool,
    /// The version before a switch is held for as long as Tenir does.
    holds: bool,
    /// KEDA is slow to let go of the version that the callers left.
    lets_go_late: bool,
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
        let mut way = Way::proven(Some(HELD), 1, gpus, gpus).await;
        // The numbers of the version that serves are what changes here.
        way.older = ("no-such-version".to_owned(), Files::new());
        Self {
            way,
            needs: 1,
            knows: true,
            holds: false,
            lets_go_late: false,
            stopped: None,
            numbers: Vec::new(),
        }
    }

    /// The same, where no load of the proof is too much for one copy.
    async fn bearing_all(gpus: u32) -> Self {
        let mut way = Way::bearing_all(HELD, gpus).await;
        way.older = ("no-such-version".to_owned(), Files::new());
        Self {
            way,
            needs: 1,
            knows: true,
            holds: false,
            lets_go_late: false,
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
            // The callers of two versions are never KEDA's to count: neither
            // while they move nor once they went back.
            let both = model.versions.iter().filter(|v| !v.phase.on_trial());
            let both = both.count() > 1 && model.answers_all().is_none();
            let both = both && !self.lets_go_late;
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
                    None if had.scaler.is_some() && !self.lets_go_late => runs,
                    None => version.replicas,
                };
                let scaler = scales.map(|_| Scaler {
                    stopped: self.stopped.clone(),
                });
                let scaler = scaler.or(had.scaler.filter(|_| self.lets_go_late));
                let copies = Copies {
                    asked: Some(asked),
                    ready: asked,
                    scaler,
                };
                next.insert(name, copies);
            }
        }
        let mut there = self.way.world.on.has();
        there.copies = next;
        // As many calls as that many copies hold before one more comes.
        there.lately = self.knows.then(|| f64::from(self.needs * CALLS));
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
            if self.holds {
                self.way.starts_again_with_a_hold();
            } else {
                self.way.starts_again();
            }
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

    /// What the card says of the copies.
    async fn card(&self) -> String {
        let (_, view) = self.way.world.view("answers").await;
        let card = view.unwrap().card.into_iter();
        let copies: Vec<_> = card.filter(|line| line.label == "copies").collect();
        let [copies] = &copies[..] else {
            panic!("one line: {copies:#?}");
        };
        copies.value.clone()
    }

    /// Another version was tried and passed its proof, and the callers are where
    /// they were.
    async fn passes_its_proof(&mut self) -> String {
        self.until("the newer one is tried", |m| {
            m.tried().is_some_and(|v| v.phase == ModelPhase::Proving)
        })
        .await;
        for _ in 0..8 {
            self.ticks(1).await;
            if self.way.world.on.runs().is_some() {
                self.way.world.on.measures(100);
            }
        }
        self.ticks(2).await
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
    let card = lab.card().await;
    lab.way.said.push(card);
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
        way: Way::proven(None, 1, 4, 4).await,
        needs: 3,
        knows: true,
        holds: false,
        lets_go_late: false,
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
    // Nobody is told less than what it does to the callers.
    lab.way.world.hold("platform.yaml", Gate::Pending);
    lab.ticks(2).await;
    let card = lab.card().await;
    assert!(
        card.contains("2 of the 5 copies that serve now go together"),
        "{card}"
    );
    lab.way.world.lets_go();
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
    let says = lab.passes_its_proof().await;
    let then = "in a quieter hour, once 2 copies are enough for its calls: they need 3 copies now";
    assert!(says.contains(then), "{says}");
    assert!(
        says.contains("growth raises `nvidia-h100-80gb` to 6"),
        "{says}"
    );
    let placed = lab.way.placed().await;
    assert!(placed.scaling.is_some());
    assert!(placed.tried().is_some());
    lab.needs = 2;
    lab.until("the callers moved", |m| m.versions.len() == 1)
        .await;
}

/// Whatever the room: the number of the older one is fixed at what the calls
/// need, the newer one grows to as many, and the usual numbers are back once it
/// serves alone.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_version_takes_over_with_as_many_copies_as_the_calls_need() {
    type Numbers = Vec<(Vec<u32>, bool)>;
    let fixed = |numbers: &[&[u32]]| -> Numbers {
        let numbers = numbers.iter();
        numbers.map(|n| (n.to_vec(), false)).collect()
    };
    let follows = |most: u32| vec![(vec![most], true), (vec![most, 1], true)];
    // With room for three, one copy of each: two run again after that.
    let three = fixed(&[&[2], &[2, 1], &[1, 1], &[1], &[2]]);
    let mut five = follows(4);
    five.extend(fixed(&[&[2, 1], &[2, 2], &[2]]));
    five.push((vec![4], true));
    let mut six = follows(5);
    six.extend(fixed(&[&[3, 1], &[3, 2], &[3, 3], &[3]]));
    six.push((vec![5], true));
    for (gpus, needs, numbers) in [(3, 1, three), (5, 2, five), (6, 3, six)] {
        let mut lab = if gpus == 3 {
            let mut lab = Lab::of(gpus).await;
            lab.ticks(6).await;
            lab.numbers.clear();
            lab
        } else {
            Lab::following(gpus).await
        };
        lab.needs = needs;
        lab.ticks(1).await;
        lab.way.commit(file(NEXT, gpus));
        let last = numbers.last().unwrap().0[0];
        lab.until("it serves alone, as usual", |m| {
            m.versions.len() == 1
                && m.versions[0].source.to_string() == NEXT
                && m.versions[0].replicas == last
        })
        .await;
        lab.ticks(1).await;
        assert_eq!(lab.numbers, numbers, "with {gpus} GPUs");
    }
}

/// The version before is held for two hours. It keeps the copies with which it
/// carried the callers, and the new one follows them on the GPUs that this
/// leaves. A way back waits for nothing that scales the new one, and once the
/// older one is alone it has the usual numbers again.
#[tokio::test(flavor = "multi_thread")]
async fn a_version_that_took_over_follows_its_callers_while_the_other_is_held() {
    let mut lab = Lab::following(5).await;
    lab.needs = 2;
    lab.holds = true;
    lab.way.commit(file(NEXT, 5));
    lab.until("it follows in the hold", |m| {
        m.versions[0].phase == ModelPhase::Leaving && m.scaling.is_some()
    })
    .await;
    let placed = lab.way.placed().await;
    let scaling = placed.scaling.as_ref().unwrap();
    assert_eq!((scaling.least, scaling.calls_per_copy), (2, CALLS));
    lab.needs = 3;
    let says = lab.ticks(3).await;
    assert!(
        says.contains("3 copies serve now, between 2 and 3, as its callers need them"),
        "{says}"
    );
    let numbers = [
        (vec![4], true),
        (vec![4, 1], true),
        (vec![2, 1], false),
        (vec![2, 2], false),
        (vec![2, 3], true),
    ];
    assert_eq!(lab.numbers, numbers);

    // The team wants the older one again, and KEDA does not let go.
    lab.lets_go_late = true;
    lab.numbers.clear();
    lab.way.commit(file(SHOP, 5));
    lab.until("they are back", |m| {
        m.versions[0].phase == ModelPhase::Serving
    })
    .await;
    let placed = lab.way.placed().await;
    assert_eq!(placed.scaling, None);
    let copies: Vec<u32> = placed.versions.iter().map(|v| v.replicas).collect();
    assert_eq!(copies, [2, 2], "the one that leaves needs no more");
    let back = "Send the callers of growth/answers on lab back to its version";
    let opened = &lab.way.opened;
    assert!(opened.iter().any(|t| t.starts_with(back)), "{opened:#?}");
    lab.until("the older one follows them again", |m| {
        m.versions.len() == 1 && m.scaling.is_some()
    })
    .await;
    assert_eq!(lab.way.placed().await.versions[0].replicas, 4);
}

/// Where nothing scales a model, the new one has all of those GPUs in the hold:
/// with room for three, two copies, though one carried the callers over.
#[tokio::test(flavor = "multi_thread")]
async fn without_a_count_the_new_version_has_every_gpu_in_the_hold() {
    let mut lab = Lab::of(3).await;
    lab.ticks(6).await;
    lab.numbers.clear();
    lab.holds = true;
    lab.way.commit(file(NEXT, 3));
    lab.until("it has two", |m| {
        m.versions[0].phase == ModelPhase::Leaving && m.versions[1].replicas == 2
    })
    .await;
    lab.ticks(3).await;
    assert!(!lab.has_keda().await, "nobody needs it for two hours");
    let numbers = [vec![2], vec![2, 1], vec![1, 1], vec![1, 2]];
    let numbers = numbers.map(|copies| (copies, false));
    assert_eq!(lab.numbers, numbers);
    // The hold is over.
    lab.holds = false;
    lab.until("the older one went", |m| m.versions.len() == 1)
        .await;
    lab.ticks(3).await;
    assert_eq!(lab.way.placed().await.versions[0].replicas, 2);
    assert!(lab.way.world.open().await.is_empty());
}

/// With room for three, two copies of both do not fit. While the calls need two,
/// the callers stay. That holds up to the last moment: calls that come once the
/// number is down bring the second copy back.
#[tokio::test(flavor = "multi_thread")]
async fn with_room_for_three_the_callers_move_in_a_quieter_hour() {
    let mut lab = Lab::of(3).await;
    lab.needs = 2;
    lab.ticks(6).await;
    lab.way.commit(file(NEXT, 3));
    lab.numbers.clear();
    let says = lab.passes_its_proof().await;
    let then = "in a quieter hour, once 1 copy is enough for its calls: they need 2 copies now";
    assert!(says.contains(then), "{says}");
    assert!(
        says.contains("growth raises `nvidia-h100-80gb` to 4"),
        "{says}"
    );
    // Without a number of its calls nothing says that one would do.
    lab.knows = false;
    lab.needs = 1;
    let says = lab.ticks(2).await;
    assert!(says.contains("nothing says with how few"), "{says}");
    let both = [(vec![2], false), (vec![2, 1], false)];
    assert_eq!(lab.numbers, both);

    lab.knows = true;
    lab.way.world.hold("changelog/", Gate::Pending);
    lab.until("one carries the callers", |m| m.versions[0].replicas == 1)
        .await;
    lab.ticks(2).await;
    assert_eq!(lab.way.world.open().await.len(), 1, "they are let in next");
    lab.needs = 2;
    lab.until("two again", |m| m.versions[0].replicas == 2)
        .await;
    assert!(lab.way.placed().await.tried().is_some());
    lab.needs = 1;
    lab.way.world.lets_go();
    lab.until("the callers moved", |m| m.versions.len() == 1)
        .await;
    let says = lab.ticks(3).await;
    assert!(
        says.contains("2 copies serve now, and that number stays"),
        "{says}"
    );
}

/// No load of the proof was too much for one copy: how many calls one holds at
/// most is not known, nothing scales by a guess, and the status says so. What it
/// held at least is enough to move the callers.
#[tokio::test(flavor = "multi_thread")]
async fn a_proof_that_found_no_limit_scales_nothing() {
    let mut lab = Lab::bearing_all(4).await;
    let says = lab.ticks(8).await;
    assert!(
        says.contains("did not find the most that one holds"),
        "{says}"
    );
    let placed = lab.way.placed().await;
    assert_eq!((placed.versions[0].replicas, placed.scaling), (2, None));
    assert!(!lab.has_keda().await);
    let (_, entry) = lab.way.world.proofs().await.remove(0);
    assert!(
        entry.contains("40.00 calls at a time on one copy at least"),
        "{entry}"
    );
}

/// A copy that Prometheus does not reach is named.
#[tokio::test(flavor = "multi_thread")]
async fn a_copy_that_is_not_read_is_named() {
    let mut lab = Lab::following(4).await;
    lab.way.world.on.has().unreached = vec!["answers-x-kserve-7c".into()];
    let says = lab.ticks(1).await;
    assert!(
        says.contains("has not reached its copy `answers-x-kserve-7c` for minutes"),
        "{says}"
    );
}

/// The charter names another Prometheus and drops it again. For as long as there
/// is none, nothing scales the copies and they stay, and the platform goes on.
#[tokio::test(flavor = "multi_thread")]
async fn without_a_prometheus_the_copies_stay_and_nothing_else_waits() {
    let mut lab = Lab::following(4).await;
    lab.needs = 3;
    lab.ticks(1).await;
    let registry = "registry: ghcr.io/acme/agents";
    let named = format!("{registry}\n  prometheus: {NAMED}");
    lab.way.world.charters(registry, &named).await;
    for _ in 0..8 {
        lab.ticks(1).await;
        lab.tick().await;
    }
    let file = lab.scaler_file().await.unwrap();
    assert!(file.contains(NAMED), "{file}");
    let main = lab.way.world.main().await;
    let has = |main: &Snapshot| {
        let components = &main.platforms[&self::lab()].components;
        components.iter().any(|c| c.pack.as_str() == "prometheus")
    };
    assert!(!has(&main), "the charter's own is used");

    // Tenir's own takes its place, and has not come yet.
    lab.way.world.hold("serving/prometheus", Gate::Pending);
    lab.way.world.charters(&named, registry).await;
    let mut says = String::new();
    for _ in 0..6 {
        lab.ticks(1).await;
        says = lab.tick().await;
    }
    assert_eq!(lab.scaler_file().await, None, "{:#?}", lab.way.said);
    assert!(!has(&lab.way.world.main().await));
    assert!(
        says.contains("3 copies serve now, and their number does not follow its callers now"),
        "{says}"
    );
    assert!(lab.asked().await.is_empty());
    let placed = lab.way.placed().await;
    assert!(placed.scaling.is_some());
    lab.way.world.lets_go();
    for _ in 0..10 {
        lab.ticks(1).await;
        lab.tick().await;
    }
    assert!(has(&lab.way.world.main().await));
    assert!(lab.scaler_file().await.unwrap().contains(OWN));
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
        assert!(lab.has_keda().await, "only KEDA lets go of it");
        let open = lab.way.world.open().await;
        assert!(open.iter().all(|c| !c.title.contains("keda")), "{open:#?}");
    }
    for _ in 0..4 {
        lab.applies().await;
        lab.way.starts_again();
        let (_, says) = lab.way.world.tick("answers").await;
        lab.way.said.push(says);
    }
    assert!(lab.way.world.placed("answers").await.is_none());
    for _ in 0..10 {
        lab.ticks(1).await;
        lab.tick().await;
    }
    assert!(!lab.has_keda().await, "nothing is left for it to do");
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
