// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the results of a proof's Jobs say of a version.

use tenir_record::Name;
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
    /// None has missed yet, and a class with a promise lacks a result.
    Open,
}

/// The verdict on the results there are, one for each Job. A class that
/// promises nothing never holds it up: its Job runs before the last one, for
/// what it measures.
pub fn verdict(model: &PlacedModel, results: &[&Done]) -> Verdict {
    let promised = model.classes.iter().filter(|c| c.promise.slo().is_some());
    let promised: Vec<&Name> = promised.map(|c| &c.name).collect();
    // The lowest stage of a Job, and the classes that it has to have.
    let of = |alone: Option<&Name>| {
        let done = results.iter().find(|d| d.alone.as_ref() == alone);
        done.and_then(|done| done.stages.first())
    };
    let mut jobs: Vec<(Option<&Vec<Measured>>, Vec<&Name>)> = Vec::new();
    jobs.extend(promised.iter().map(|class| (of(Some(class)), vec![*class])));
    if model.classes.len() > 1 {
        jobs.push((of(None), promised.clone()));
    }
    let measured = |(lowest, classes): &(Option<&Vec<Measured>>, Vec<&Name>)| {
        lowest.is_some_and(|lowest| {
            let has = |class: &&Name| lowest.iter().any(|m| m.class == **class);
            classes.iter().all(has)
        })
    };
    if jobs
        .iter()
        .any(|(lowest, _)| lowest.is_some_and(|l| !missed(model, l).is_empty()))
    {
        Verdict::Missed
    } else if !promised.is_empty() && jobs.iter().all(measured) {
        Verdict::Passed
    } else {
        Verdict::Open
    }
}
