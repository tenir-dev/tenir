// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the results of a proof's Jobs say of a version.

use tenir_record::model::PlacedModel;
use tenir_record::traffic::Slo;

use super::report::{Done, Measured};

/// Whether a class kept its promise at one stage: at least the promised share
/// of the requests sent got a whole answer within both times. A stage that
/// sent nothing keeps nothing.
pub fn keeps(measured: &Measured, slo: &Slo) -> bool {
    let kept = u128::from(measured.kept.unwrap_or(0)) * 10_000;
    let promised = u128::from(slo.goodput.hundredths()) * u128::from(measured.sent);
    measured.sent > 0 && kept >= promised
}

/// The classes that missed what the model promises at one stage, in the
/// order of the model's classes. One that promises nothing never does.
pub fn missed<'a>(model: &PlacedModel, stage: &'a [Measured]) -> Vec<&'a Measured> {
    let classes = model.classes.iter();
    classes
        .filter_map(|class| {
            let slo = class.promise.slo()?;
            let measured = stage.iter().find(|m| m.class == class.name)?;
            (!keeps(measured, slo)).then_some(measured)
        })
        .collect()
}

/// What a first proof says of a version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Every class with a promise keeps it at its lowest stage, alone and
    /// beside the others.
    Passed,
    /// One does not. No further Job can change that.
    Missed,
    /// None has missed yet, and there are Jobs without a result.
    Open,
}

/// The verdict on the results there are, one for each Job.
pub fn verdict(model: &PlacedModel, results: &[&Done]) -> Verdict {
    let mut open = false;
    let mut look = |done: Option<&&Done>, classes: &[&tenir_record::Name]| {
        let lowest = done.and_then(|done| done.stages.first());
        let Some(lowest) = lowest else {
            open = true;
            return false;
        };
        // One that its Job did not measure has no result either.
        open |= classes
            .iter()
            .any(|class| !lowest.iter().any(|m| m.class == **class));
        !missed(model, lowest).is_empty()
    };
    let classes: Vec<_> = model.classes.iter().map(|c| &c.name).collect();
    let mut any = false;
    for class in &classes {
        let alone = results.iter().find(|d| d.alone.as_ref() == Some(class));
        any |= look(alone, &[class]);
    }
    if classes.len() > 1 {
        any |= look(results.iter().find(|d| d.alone.is_none()), &classes);
    }
    match (any, open) {
        (true, _) => Verdict::Missed,
        (false, true) => Verdict::Open,
        (false, false) => Verdict::Passed,
    }
}
