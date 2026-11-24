// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A workload's runs over time, drawn by the server as SVG inside the page:
//! how long each ran, and its peak memory against the workload's limit,
//! oldest on the left. It draws only the runs that the cluster still holds,
//! which the runs table under it lists again, and says what it shows in
//! words. A failed run is drawn hollow and marked with a cross, and its
//! word and exit code are in the table: never by colour alone.
//!
//! This module computes the chart's geometry and words. The template draws
//! it, so that every text in it is escaped as everywhere else.

use jiff::Timestamp;
use serde::Serialize;

use crate::keeper::Run;

/// The most runs a chart draws.
pub const MOST: usize = 50;

/// The width of the drawing, in its own units.
const WIDTH: f64 = 720.0;
/// Where the bars start, after the panels' labels.
const LEFT: f64 = 92.0;
/// The height of one panel's bars.
const PANEL: f64 = 64.0;
/// The space above the first panel, between the two, and below the second.
const TOP: f64 = 18.0;
const BETWEEN: f64 = 30.0;

/// One bar.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Bar {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub failed: bool,
    /// What a pointer over the bar shows: the run, and its figure.
    pub title: String,
}

/// A failed run's cross, above its bar.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Cross {
    pub x: f64,
    pub y: f64,
}

/// A chart, ready to draw.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Chart {
    /// Its name: "Runs over time · the 34 runs the cluster holds, since
    /// 2026-10-26".
    pub name: String,
    /// What it shows, in words.
    pub line: String,
    pub width: f64,
    pub height: f64,
    pub left: f64,
    pub ran_y: f64,
    pub memory_y: f64,
    pub ran: Vec<Bar>,
    pub memory: Vec<Bar>,
    pub crosses: Vec<Cross>,
    /// The memory limit's line, when the runs name a limit.
    pub limit: Option<Limit>,
    /// The latest failure, as the panel's right edge says it.
    pub failure: Option<String>,
    pub ran_top: String,
    pub memory_top: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Limit {
    pub y: f64,
    pub label: String,
}

/// A figure in seconds, as people say it: "41.7 s", "3 min", "1 h 5 min".
pub fn seconds(s: f64) -> String {
    if s < 60.0 {
        format!("{s:.1} s")
    } else if s < 3600.0 {
        format!("{} min", (s / 60.0).round())
    } else {
        let minutes = (s / 60.0).round() as u64;
        format!("{} h {} min", minutes / 60, minutes % 60)
    }
}

/// Bytes as people say them: "612 MB", "2.0 GB".
pub fn bytes(b: u64) -> String {
    let b = b as f64;
    if b < 1e6 {
        format!("{:.0} kB", b / 1e3)
    } else if b < 1e9 {
        format!("{:.0} MB", b / 1e6)
    } else {
        format!("{:.1} GB", b / 1e9)
    }
}

/// A Kubernetes memory quantity in bytes: `2Gi`, `512Mi`, `3G`.
pub fn quantity(text: &str) -> Option<u64> {
    let text = text.trim();
    let split = text
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let number: f64 = number.parse().ok()?;
    let factor: f64 = match unit {
        "" => 1.0,
        "Ki" => 1024.0,
        "Mi" => 1024.0 * 1024.0,
        "Gi" => 1024.0 * 1024.0 * 1024.0,
        "Ti" => 1024.0_f64.powi(4),
        "k" => 1e3,
        "M" => 1e6,
        "G" => 1e9,
        "T" => 1e12,
        _ => return None,
    };
    Some((number * factor) as u64)
}

/// The middle of some figures.
fn median(mut figures: Vec<f64>) -> Option<f64> {
    if figures.is_empty() {
        return None;
    }
    figures.sort_by(|a, b| a.total_cmp(b));
    Some(figures[figures.len() / 2])
}

/// When a run started, in a few words: "Thu 20 Nov, 07:00 UTC".
pub fn started(run: &Run) -> String {
    run.started
        .as_deref()
        .and_then(|s| s.parse::<Timestamp>().ok())
        .map_or_else(
            || "at a time the cluster did not keep".to_owned(),
            |at| at.strftime("%a %-d %b, %H:%M UTC").to_string(),
        )
}

/// How a failed run ended, in words: "out of memory" for a run killed at
/// its limit, otherwise its exit code.
pub fn failed_how(run: &Run) -> String {
    let Some(result) = &run.result else {
        return "without a result".to_owned();
    };
    let limit = result.memory_limit.as_deref().and_then(quantity);
    let at_limit = limit.is_some_and(|l| result.peak_memory_bytes as f64 >= l as f64 * 0.9);
    match result.exit_code {
        Some(137) if at_limit => "out of memory".to_owned(),
        Some(code) => format!("with exit code {code}"),
        None => match result.outcome.as_str() {
            "deadline" => "at its deadline".to_owned(),
            "logLost" => "with its log lost".to_owned(),
            _ => "without an exit code".to_owned(),
        },
    }
}

/// The chart of `runs`, the latest first as the keeper lists them, or
/// `None` with fewer than two runs: a chart starts with the second.
pub fn chart(runs: &[Run]) -> Option<Chart> {
    let ended: Vec<&Run> = runs
        .iter()
        .filter(|r| matches!(r.state.as_str(), "succeeded" | "failed"))
        .take(MOST)
        .collect();
    if ended.len() < 2 {
        return None;
    }
    // Oldest on the left.
    let drawn: Vec<&Run> = ended.into_iter().rev().collect();
    let ran: Vec<f64> = drawn
        .iter()
        .map(|r| {
            r.result
                .as_ref()
                .and_then(|x| x.ran_for_seconds)
                .unwrap_or(0.0)
        })
        .collect();
    let peaks: Vec<u64> = drawn
        .iter()
        .map(|r| r.result.as_ref().map_or(0, |x| x.peak_memory_bytes))
        .collect();
    let limit = drawn.iter().rev().find_map(|r| {
        r.result
            .as_ref()
            .and_then(|x| x.memory_limit.as_deref())
            .and_then(|l| Some((l.to_owned(), quantity(l)?)))
    });
    let ran_max = ran.iter().copied().fold(0.0_f64, f64::max).max(1.0);
    let memory_max = peaks
        .iter()
        .copied()
        .max()
        .unwrap_or(0)
        .max(limit.as_ref().map_or(0, |(_, b)| *b))
        .max(1) as f64;
    let slot = (WIDTH - LEFT) / drawn.len() as f64;
    let width = (slot * 0.7).max(1.0);
    let ran_y = TOP;
    let memory_y = TOP + PANEL + BETWEEN;
    let mut ran_bars = Vec::new();
    let mut memory_bars = Vec::new();
    let mut crosses = Vec::new();
    for (i, run) in drawn.iter().enumerate() {
        let x = LEFT + slot * i as f64 + (slot - width) / 2.0;
        let failed = run.state == "failed";
        let ran_height = (ran[i] / ran_max * PANEL).max(1.0);
        let memory_height = (peaks[i] as f64 / memory_max * PANEL).max(1.0);
        let when = started(run);
        ran_bars.push(Bar {
            x,
            y: ran_y + PANEL - ran_height,
            width,
            height: ran_height,
            failed,
            title: format!("{}, {when}: ran for {}", run.job, seconds(ran[i])),
        });
        memory_bars.push(Bar {
            x,
            y: memory_y + PANEL - memory_height,
            width,
            height: memory_height,
            failed,
            title: format!("{}, {when}: peak memory {}", run.job, bytes(peaks[i])),
        });
        if failed {
            crosses.push(Cross {
                x: x + width / 2.0,
                y: ran_y + PANEL - ran_height - 3.0,
            });
        }
    }
    let failures: Vec<&&Run> = drawn.iter().filter(|r| r.state == "failed").collect();
    let latest = failures.last();
    let failure = latest.map(|run| {
        let code = run
            .result
            .as_ref()
            .and_then(|r| r.exit_code)
            .map_or(String::new(), |c| format!(" {c}"));
        format!("failed{code} on {}", started(run))
    });
    let first = drawn.first().map(|r| started(r)).unwrap_or_default();
    let name = format!(
        "Runs over time · the {} runs the cluster holds, since {first}",
        drawn.len()
    );
    let mut line = String::new();
    if let (Some(ran), Some(peak)) = (
        median(ran.clone()),
        median(peaks.iter().map(|p| *p as f64).collect()),
    ) {
        line = format!(
            "Runs take about {} and peak near {}.",
            seconds(ran),
            bytes(peak as u64)
        );
    }
    match (failures.len(), latest) {
        (0, _) | (_, None) => line.push_str(" None failed."),
        (1, Some(run)) => line.push_str(&format!(
            " One failed, {}, on {}.",
            failed_how(run),
            started(run)
        )),
        (n, Some(run)) => line.push_str(&format!(
            " {n} failed; the latest {}, on {}.",
            failed_how(run),
            started(run)
        )),
    }
    Some(Chart {
        name,
        line: line.trim().to_owned(),
        width: WIDTH,
        height: memory_y + PANEL + TOP,
        left: LEFT,
        ran_y,
        memory_y,
        ran: ran_bars,
        memory: memory_bars,
        crosses,
        limit: limit.map(|(text, b)| Limit {
            y: memory_y + PANEL - (b as f64 / memory_max * PANEL),
            label: format!("limit {text}"),
        }),
        failure,
        ran_top: seconds(ran_max),
        memory_top: bytes(memory_max as u64),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keeper::RunResult;

    fn run(n: usize, failed: bool) -> Run {
        Run {
            job: format!("release-notes-{n}"),
            started: Some(format!("2026-11-{:02}T07:00:00Z", 1 + n % 28)),
            state: if failed { "failed" } else { "succeeded" }.into(),
            result: Some(RunResult {
                outcome: "exited".into(),
                exit_code: Some(if failed { 137 } else { 0 }),
                ran_for_seconds: Some(if failed { 9.8 } else { 41.7 }),
                peak_memory_bytes: if failed { 2_147_000_000 } else { 612_000_000 },
                memory_limit: Some("2Gi".into()),
                scenario: None,
            }),
        }
    }

    #[test]
    fn a_chart_starts_with_the_second_run() {
        assert!(chart(&[]).is_none());
        assert!(chart(&[run(1, false)]).is_none());
        let going = Run {
            state: "running".into(),
            result: None,
            ..run(2, false)
        };
        assert!(
            chart(&[going, run(1, false)]).is_none(),
            "a run still going is not drawn"
        );
        assert!(chart(&[run(2, false), run(1, false)]).is_some());
    }

    #[test]
    fn fifty_runs_with_one_failure_say_it_in_words() {
        // The keeper lists the latest first.
        let runs: Vec<Run> = (0..60).rev().map(|n| run(n, n == 40)).collect();
        let chart = chart(&runs).unwrap();
        assert_eq!(chart.ran.len(), MOST, "the cluster's last fifty");
        assert_eq!(chart.crosses.len(), 1);
        assert!(chart.ran.iter().filter(|b| b.failed).count() == 1);
        assert!(
            chart
                .name
                .starts_with("Runs over time · the 50 runs the cluster holds, since ")
        );
        assert_eq!(
            chart.line,
            "Runs take about 41.7 s and peak near 612 MB. One failed, out of memory, on Fri 13 Nov, 07:00 UTC."
        );
        assert_eq!(
            chart.failure.as_deref(),
            Some("failed 137 on Fri 13 Nov, 07:00 UTC")
        );
        assert_eq!(chart.limit.as_ref().unwrap().label, "limit 2Gi");
        // Oldest on the left.
        assert!(
            chart.ran[0].title.starts_with("release-notes-10,"),
            "{}",
            chart.ran[0].title
        );
        for bar in chart.ran.iter().chain(&chart.memory) {
            assert!(bar.x >= LEFT && bar.x + bar.width <= WIDTH + 0.001);
            assert!(bar.height >= 1.0);
        }
    }

    #[test]
    fn figures_read_as_people_say_them() {
        assert_eq!(seconds(41.66), "41.7 s");
        assert_eq!(seconds(185.0), "3 min");
        assert_eq!(seconds(3900.0), "1 h 5 min");
        assert_eq!(bytes(612_000_000), "612 MB");
        assert_eq!(bytes(2_147_483_648), "2.1 GB");
        assert_eq!(quantity("2Gi"), Some(2_147_483_648));
        assert_eq!(quantity("512Mi"), Some(536_870_912));
        assert_eq!(quantity("3G"), Some(3_000_000_000));
        assert_eq!(quantity("lots"), None);
    }
}
