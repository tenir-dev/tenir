// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the servers of one version say of themselves over a stretch of time,
//! such as one stage of a proof: how full the cache was, how much of the
//! prompts it held, what waited and what was put back. They know no class.
//!
//! None of it is a judgment. A number that Prometheus does not have is left
//! out, and nothing should wait for one.

use std::time::Duration;

use tenir_record::model::{ModelVersion, PlacedModel};
use tenir_record::values::Timestamp;

use tenir_packs::render::model_door;

use super::counted::{Page, pages};
use super::queries::{
    self, CACHE_USED, FOUND, FOUND_BESIDE, LOOKED_UP, LOOKED_UP_BESIDE, PUT_BACK, RUNNING, WAITING,
};
use super::{BLIND_AFTER, Blind, Prometheus, WITHIN, Why, at};

/// A number that goes up and down, over all scrapes of all copies.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Level {
    pub mean: f64,
    /// The highest that one copy had.
    pub most: f64,
}

/// What the servers of a version said. Each is nothing when Prometheus does
/// not have it.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Said {
    /// How many copies were read.
    pub copies: usize,
    /// How much of a copy's cache was in use, from 0 to 1.
    pub cache_used: Option<Level>,
    /// The requests of one copy that waited, and those that ran.
    pub waiting: Option<Level>,
    pub running: Option<Level>,
    /// How much of the tokens looked up in the GPU's cache it had, from 0 to
    /// 1, and the same of the cache beside it. Nothing too when no token was
    /// looked up.
    pub found: Option<f64>,
    pub found_beside: Option<f64>,
    /// The requests put back to wait, since the cache had no room for them.
    pub put_back: Option<u64>,
}

/// What the servers of `version` said between `from` and `to`. The numbers are
/// those of the scrapes in between, so a stretch shorter than the time between
/// two of them may have none.
pub async fn between(
    prometheus: &Prometheus,
    model: &PlacedModel,
    version: &ModelVersion,
    from: &Timestamp,
    to: &Timestamp,
) -> Result<Said, Blind> {
    let long = at(to).saturating_sub(at(from)).max(0) + BLIND_AFTER;
    let query = queries::of_servers(
        &model_door::models_namespace(&model.team),
        &[&model_door::version_name(model, version)],
        &[
            CACHE_USED,
            WAITING,
            RUNNING,
            LOOKED_UP,
            FOUND,
            LOOKED_UP_BESIDE,
            FOUND_BESIDE,
            PUT_BACK,
        ],
        Duration::from_millis(long.unsigned_abs()),
    );
    let look = async {
        let pages = pages(prometheus.ask(&query, to).await?)?;
        let pages: Vec<Page> = pages.into_iter().map(|(_, page)| page).collect();
        Ok(said(&pages, at(from), at(to))?)
    };
    prometheus.in_time(WITHIN, look).await
}

fn said(pages: &[Page], from: i64, to: i64) -> Result<Said, Why> {
    let read = |page: &&Page| page.reads.iter().any(|at| from < *at && *at <= to);
    let level = |name: &str| {
        let values: Vec<f64> = pages
            .iter()
            .flat_map(|page| &page.series)
            .filter(|series| series.name() == name)
            .flat_map(|series| &series.samples)
            .filter(|sample| from < sample.at && sample.at <= to)
            .map(|sample| sample.value)
            .collect();
        #[allow(clippy::cast_precision_loss)]
        let count = values.len() as f64;
        (!values.is_empty()).then(|| Level {
            mean: values.iter().sum::<f64>() / count,
            most: values.iter().copied().fold(0.0, f64::max),
        })
    };
    let rose = |name: &str| {
        let of_page = |page: &Page| -> Vec<u64> {
            let all = page.window(from, to).map(|reads| page.rises(reads));
            all.into_iter()
                .flatten()
                .filter(|(series, _)| {
                    series.name() == name
                        && series
                            .samples
                            .iter()
                            .any(|sample| from < sample.at && sample.at <= to)
                })
                .map(|(_, rose)| rose)
                .collect()
        };
        let all: Vec<u64> = pages.iter().flat_map(of_page).collect();
        (!all.is_empty()).then(|| all.iter().sum::<u64>())
    };
    let share = |found: &str, looked_up: &str| {
        let (found, looked_up) = rose(found).zip(rose(looked_up))?;
        #[allow(clippy::cast_precision_loss)]
        (looked_up > 0).then(|| (found as f64 / looked_up as f64).min(1.0))
    };
    let copies = pages.iter().filter(read).count();
    Ok(Said {
        copies,
        cache_used: level(CACHE_USED),
        waiting: level(WAITING),
        running: level(RUNNING),
        found: share(FOUND, LOOKED_UP),
        found_beside: share(FOUND_BESIDE, LOOKED_UP_BESIDE),
        put_back: rose(PUT_BACK),
    })
}

#[cfg(test)]
pub(super) fn said_of(answer: Vec<super::Series>, from: i64, to: i64) -> Result<Said, Why> {
    let pages: Vec<Page> = pages(answer)?.into_iter().map(|(_, page)| page).collect();
    said(&pages, from, to)
}
