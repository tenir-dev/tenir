// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! How the callers of a model move from the version that serves to a newer
//! one.
//!
//! The newer version is tried beside the older one, which answers every call
//! meanwhile. Once its proof passed, the callers move in steps, and each step
//! is one change of the entry:
//!
//! | Step | What it does |
//! | --- | --- |
//! | [`Step::Opens`] | The newer version answers as many calls as its first copies carry. |
//! | [`Step::Grows`] | It gets one copy more, and no more calls yet. |
//! | [`Step::Shifts`] | Its copies are ready, and it answers more calls. |
//! | [`Step::Ends`] | The older version was held long enough, and goes. |
//!
//! The older version keeps all its copies until the newer one answers every
//! call, and for a while after that: its phase is `leaving` then, its server
//! stays up, and no call goes to it. So at each step there are enough of both
//! to answer, and the callers can go back.
//!
//! [`PlacedModel::taken_back`] is that way back, from any step but the last:
//! one change gives the older version every call again. The newer one is
//! leaving then, and [`Step::Clears`] takes it away. Its copies follow no
//! caller any more, and the change waits for nothing that scaled them.
//!
//! [`PlacedModel::next_step`] is the one place that says what the next step
//! is, and [`PlacedModel::taken_back`] the one that says how the callers go
//! back. Tenir makes those changes once the cluster is ready for them, or
//! needs them, and the gate lets no other one move a caller.

use super::{ModelPhase, ModelVersion, PlacedModel};
use crate::traffic::PlacedClass;

/// One step of a model's callers to a newer version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// The version that passed its proof answers its first callers.
    Opens,
    /// The version gets one copy more.
    Grows,
    /// The version answers more of the calls.
    Shifts,
    /// The older version goes.
    Ends,
    /// The newer version goes, whose callers were taken back.
    Clears,
}

impl PlacedModel {
    /// Whether a version answers the model's callers, or did until another
    /// took over.
    pub fn answers(&self) -> bool {
        self.versions.iter().any(|v| !v.phase.on_trial())
    }

    /// The version that is tried beside the one that serves.
    pub fn tried(&self) -> Option<&ModelVersion> {
        let on_trial = self.versions.iter().find(|v| v.phase.on_trial());
        on_trial.filter(|_| self.answers())
    }

    /// The version by whose answers the model is judged: the one that serves,
    /// and until a newer one answers every call, the older of the two.
    pub fn answering(&self) -> Option<&ModelVersion> {
        let mut versions = self.versions.iter();
        versions.find(|v| v.phase == ModelPhase::Serving)
    }

    /// The classes and promises that `version` is held to: its own while the
    /// model's callers are still promised something else.
    pub fn classes_for<'a>(&'a self, version: &'a ModelVersion) -> &'a [PlacedClass] {
        version.classes.as_deref().unwrap_or(&self.classes)
    }

    /// The model as if version `id` were its only one, with the classes that
    /// this version is held to.
    pub fn only(&self, id: &str) -> Option<Self> {
        let mut version = self.versions.iter().find(|v| v.id == id)?.clone();
        let classes = version.classes.take();
        let mut only = self.clone();
        only.classes = classes.unwrap_or(only.classes);
        only.versions = vec![version];
        Some(only)
    }

    /// The model without the version that is tried beside the one that
    /// serves.
    pub fn without_tried(&self) -> Option<Self> {
        self.tried()?;
        let mut rest = self.clone();
        rest.versions.retain(|v| !v.phase.on_trial());
        Some(rest.with_the_volume_it_needs())
    }

    /// No version is left whose files Tenir fetches: nor is their volume.
    fn with_the_volume_it_needs(mut self) -> Self {
        if self.versions.iter().all(|v| v.source.is_a_volume()) {
            self.volume_size = None;
        }
        self
    }

    /// The next step of the callers to the newer version, or the last one
    /// after they were taken back, and the entry that it makes. None where no
    /// version is taking over: there is one version, or the newer one's files
    /// are still fetched.
    ///
    /// Whether the step may be made yet is not in the record: the proof has
    /// passed, the copies are ready, or the last answers are over.
    pub fn next_step(&self) -> Option<(Step, Self)> {
        let [older, newer] = self.versions.as_slice() else {
            return None;
        };
        // How many of 100 calls the copies of the newer version carry, where
        // each carries what one of the older version does.
        let carries = |copies: u32| {
            let of = u64::from(older.replicas.max(1));
            u32::try_from((100 * u64::from(copies) / of).clamp(1, 100)).unwrap_or(100)
        };
        let mut next = self.clone();
        let step = match (older.phase, newer.phase) {
            (ModelPhase::Serving, ModelPhase::Proving) => {
                next.moves_to(carries(newer.replicas));
                Step::Opens
            }
            (ModelPhase::Serving, ModelPhase::Serving)
                if newer.weight < carries(newer.replicas) =>
            {
                next.moves_to(carries(newer.replicas));
                Step::Shifts
            }
            (ModelPhase::Serving, ModelPhase::Serving) => {
                next.versions[1].replicas += 1;
                Step::Grows
            }
            (ModelPhase::Leaving, ModelPhase::Serving) => {
                next.versions.remove(0);
                next = next.with_the_volume_it_needs();
                Step::Ends
            }
            (ModelPhase::Serving, ModelPhase::Leaving) => {
                next.versions.remove(1);
                next = next.with_the_volume_it_needs();
                Step::Clears
            }
            (
                ModelPhase::Fetching
                | ModelPhase::Proving
                | ModelPhase::Serving
                | ModelPhase::Leaving,
                _,
            ) => return None,
        };
        Some((step, next))
    }

    /// The model with every caller back at the older version, which answered
    /// them all before the newer one came, and is still there. The newer one
    /// is leaving. None where no caller is at a newer version, or the older
    /// one is gone.
    ///
    /// The callers are promised again what the older version was proven for,
    /// and the newer one keeps the classes that it has.
    pub fn taken_back(&self) -> Option<Self> {
        let [older, newer] = self.versions.as_slice() else {
            return None;
        };
        let answered = matches!(older.phase, ModelPhase::Serving | ModelPhase::Leaving);
        if !answered || newer.phase != ModelPhase::Serving {
            return None;
        }
        let mut back = self.clone();
        let scaled = back.scaling.take();
        let [older, newer] = back.versions.as_mut_slice() else {
            return None;
        };
        if let Some(scaling) = scaled {
            newer.replicas = scaling.least;
        }
        (older.phase, older.weight) = (ModelPhase::Serving, 100);
        (newer.phase, newer.weight) = (ModelPhase::Leaving, 0);
        if let Some(classes) = older.classes.take() {
            newer.classes = Some(std::mem::replace(&mut back.classes, classes));
        }
        Some(back)
    }

    /// The newer version of two answers `weight` of 100 calls. With all of
    /// them, the older one is leaving, and what the callers are promised is
    /// what the newer one was proven for. The older one keeps the classes it
    /// had: with others its router would start again under its last answers.
    fn moves_to(&mut self, weight: u32) {
        let [older, newer] = self.versions.as_mut_slice() else {
            return;
        };
        newer.phase = ModelPhase::Serving;
        newer.weight = weight;
        older.weight = 100 - weight;
        if weight == 100 {
            older.phase = ModelPhase::Leaving;
            if let Some(classes) = newer.classes.take() {
                older.classes = Some(std::mem::replace(&mut self.classes, classes));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::Errors;

    /// A model whose older version runs `copies`, and a newer one, proven.
    fn beside(copies: u32) -> PlacedModel {
        let slo = serde_json::json!({ "ttft": "1s", "tpot": "50ms", "goodput": "99%" });
        let mut model: PlacedModel = serde_json::from_value(serde_json::json!({
            "team": "support", "name": "answers", "servedName": "answers",
            "callers": ["pod:helpdesk/web"],
            "classes": [{ "name": "chat", "slo": slo }],
            "versions": [
                {
                    "id": "", "source": "hf://acme/one:9c925d64d72725edaf899c6cb9c377fd0709d9c5",
                    "gpu": { "type": "l4", "count": 1 }, "maxModelLen": 4096, "router": "blind",
                    "replicas": copies, "weight": 100, "phase": "serving",
                },
                {
                    "id": "", "source": "hf://acme/two:9c925d64d72725edaf899c6cb9c377fd0709d9c5",
                    "gpu": { "type": "l4", "count": 1 }, "maxModelLen": 4096, "router": "blind",
                    "classes": [{ "name": "talk", "slo": slo }],
                    "replicas": 1, "weight": 0, "phase": "proving",
                },
            ],
        }))
        .unwrap();
        for version in &mut model.versions {
            version.id = version.computed_id();
        }
        model
    }

    /// Whatever the number of copies, each step leaves enough of them to
    /// answer the calls that it sends to each version, and the last one
    /// leaves the newer version alone, as large as the older one was.
    #[test]
    fn the_callers_move_one_copy_at_a_time() {
        for copies in 1..=130 {
            let mut model = beside(copies);
            let mut steps = Vec::new();
            while let Some((step, next)) = model.next_step() {
                assert_ne!(next, model);
                let answers = |m: &PlacedModel| -> u32 {
                    let serving = m.versions.iter().filter(|v| v.phase == ModelPhase::Serving);
                    serving.map(|v| v.weight).sum()
                };
                assert_eq!(answers(&next), 100, "{copies}: {next:?}");
                if step != Step::Ends {
                    let newer = &next.versions[1];
                    // A share of the calls is a whole number, one at least.
                    let carried = (100 * newer.replicas).div_ceil(copies).max(1);
                    assert!(newer.weight <= carried, "{copies}: {next:?}");
                    assert_eq!(next.versions[0].replicas, copies);
                    let took_over = newer.weight == 100;
                    assert_eq!(next.classes[0].name.as_str() == "talk", took_over);
                    assert_eq!(newer.classes.is_none(), took_over);
                    let older = next.classes_for(&next.versions[0]);
                    assert_eq!(older[0].name.as_str(), "chat");
                }
                steps.push(step);
                model = next;
                assert!(steps.len() < 300, "{copies}: it never ends");
            }
            assert_eq!(steps.first(), Some(&Step::Opens));
            assert_eq!(steps.last(), Some(&Step::Ends));
            let [newer] = model.versions.as_slice() else {
                panic!("{model:?}")
            };
            assert_eq!((newer.replicas, newer.weight), (copies, 100));
            assert_eq!(newer.phase, ModelPhase::Serving);
        }
    }

    /// From every step at which a caller is at the newer version, one change
    /// gives them all back to the older one, with the promise they had, and
    /// the newer one goes. What is left is the model as it was.
    #[test]
    fn the_callers_go_back_in_one_change() {
        let mut model = beside(3);
        let mut before = model.without_tried().unwrap();
        before.versions[0].weight = 100;
        assert_eq!(model.taken_back(), None);
        while let Some((_, next)) = model.next_step() {
            model = next;
            let Some(back) = model.taken_back() else {
                break;
            };
            let [older, newer] = back.versions.as_slice() else {
                panic!("{back:?}")
            };
            assert_eq!((older.phase, older.weight), (ModelPhase::Serving, 100));
            assert_eq!((newer.phase, newer.weight), (ModelPhase::Leaving, 0));
            assert_eq!(back.classes[0].name.as_str(), "chat");
            assert_eq!(back.classes_for(newer)[0].name.as_str(), "talk");
            let mut errors = Errors::default();
            back.validate(&mut errors, "models[0]");
            let errors = errors.into_vec();
            assert!(errors.is_empty(), "{errors:?}");
            // While the older one is held, the newer one follows its callers.
            if model.versions[0].phase == ModelPhase::Leaving {
                let mut scaled = model.clone();
                scaled.versions[1].replicas = 5;
                scaled.scaling = Some(super::super::ModelScaling {
                    least: 3,
                    calls_per_copy: 8,
                });
                let mut errors = Errors::default();
                scaled.validate(&mut errors, "models[0]");
                let errors = errors.into_vec();
                assert!(errors.is_empty(), "{errors:?}");
                assert_eq!(scaled.taken_back().as_ref(), Some(&back));
                // The last step leaves it as it follows them.
                let (step, alone) = scaled.next_step().unwrap();
                assert_eq!((step, &alone.scaling), (Step::Ends, &scaled.scaling));
            }
            // It does not turn round again, and nothing is tried by it.
            assert_eq!((back.taken_back(), back.tried()), (None, None));
            assert_eq!(back.next_step(), Some((Step::Clears, before.clone())));
        }
        assert_eq!((model.versions.len(), model.taken_back()), (1, None));
    }

    /// Nothing moves while the newer version's files are fetched, and nothing
    /// is left to do once one version is there.
    #[test]
    fn a_version_that_is_fetched_takes_no_callers() {
        let mut model = beside(1);
        let ids = [0, 1].map(|n| model.versions[n].id.clone());
        model.versions[1].phase = ModelPhase::Fetching;
        assert_eq!(model.next_step(), None);
        assert_eq!(model.tried().unwrap().id, ids[1]);
        let rest = model.without_tried().unwrap();
        assert_eq!((rest.next_step(), rest.tried()), (None, None));
        assert_eq!(rest.without_tried(), None);
        let tried = model.only(&ids[1]).unwrap();
        assert_eq!(tried.classes[0].name.as_str(), "talk");
        assert_eq!(tried.versions[0].classes, None);
        assert_eq!(model.only(&ids[0]).unwrap().classes, model.classes);
    }
}
