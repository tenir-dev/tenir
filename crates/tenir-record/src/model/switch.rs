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
//! | [`Step::Ends`] | The older version answered what it had begun, and goes. |
//!
//! The older version keeps all its copies until the newer one answers every
//! call, so at each step there are enough of both to answer.
//!
//! [`PlacedModel::next_step`] is the one place that says what the next step
//! is. Tenir makes that change once the cluster is ready for it, and the gate
//! lets no other one move a caller.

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

    /// The next step of the callers to the newer version, and the entry that
    /// it makes. None where no version is taking over: there is one version,
    /// or the newer one's files are still fetched.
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

    /// A model whose older version runs `copies`, and a newer one, proven.
    fn beside(copies: u32) -> PlacedModel {
        serde_json::from_value(serde_json::json!({
            "team": "support", "name": "answers", "servedName": "answers",
            "callers": ["pod:helpdesk/web"],
            "classes": [{ "name": "chat", "sheddable": true }],
            "versions": [
                {
                    "id": "00000001", "source": "hf://acme/one:9c925d64d72725edaf899c6cb9c377fd0709d9c5",
                    "gpu": { "type": "l4", "count": 1 }, "maxModelLen": 4096, "router": "blind",
                    "replicas": copies, "weight": 100, "phase": "serving",
                },
                {
                    "id": "00000002", "source": "hf://acme/two:9c925d64d72725edaf899c6cb9c377fd0709d9c5",
                    "gpu": { "type": "l4", "count": 1 }, "maxModelLen": 4096, "router": "blind",
                    "classes": [{ "name": "talk", "sheddable": true }],
                    "replicas": 1, "weight": 0, "phase": "proving",
                },
            ],
        }))
        .unwrap()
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

    /// Nothing moves while the newer version's files are fetched, and nothing
    /// is left to do once one version is there.
    #[test]
    fn a_version_that_is_fetched_takes_no_callers() {
        let mut model = beside(1);
        model.versions[1].phase = ModelPhase::Fetching;
        assert_eq!(model.next_step(), None);
        assert_eq!(model.tried().unwrap().id, "00000002");
        let rest = model.without_tried().unwrap();
        assert_eq!((rest.next_step(), rest.tried()), (None, None));
        assert_eq!(rest.without_tried(), None);
        let tried = model.only("00000002").unwrap();
        assert_eq!(tried.classes[0].name.as_str(), "talk");
        assert_eq!(tried.versions[0].classes, None);
        assert_eq!(model.only("00000001").unwrap().classes, model.classes);
    }
}
