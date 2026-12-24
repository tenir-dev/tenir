// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir model-proof`: tells the load generator beside it what to send, one
//! stage after another, reads its reports, and says what they say.

use std::path::Path;
use std::time::Duration;

use tenir_packs::render::model_proof::load::{
    ClassPlan, Here, JOB_SECONDS_MOST, Stage, configuration, sha256,
};
use tenir_packs::render::model_proof::{CA_FILE, GO, Plan};
use tokio::time::Instant;

use super::report::{Done, Ended, Failed, Kind, Measured, measured};
use super::verdict::keeps;

/// How often it looks whether the load generator is done.
const LOOK_EVERY: Duration = Duration::from_millis(500);

/// The report on a process's one stage, in the folder it was given.
const REPORT: &str = "stage_0_lifecycle_metrics.json";

/// The exit status of a process that the kernel killed, mostly because the
/// container's memory was full.
const KILLED: i32 = 137;

/// How much of the load generator's last words goes into the log.
const WORDS_LINES: usize = 20;

/// What a proof is asked to do, as its Job's command has it.
#[derive(Debug, Clone, Copy)]
pub struct Asked<'a> {
    /// The version that is called: `<team>/<model>@<id>`.
    pub version: &'a str,
    pub plan: &'a Plan,
    /// The folder that is shared with the load generator.
    pub work: &'a Path,
    /// The file with the token for the door, which the kubelet renews.
    pub token: &'a Path,
    /// Where the load generator finds the tokenizer.
    pub tokenizer: &'a str,
    /// The authority that signs the door's certificate, in PEM.
    pub door_ca: &'a str,
}

/// Sends the plan and measures the version. `say` gets the lines of the log.
///
/// It ends after the first stage in which a class misses its promise. A stage
/// that says nothing of the model ends it too: with a failure when it is the
/// first one, and otherwise with what came before.
pub async fn run(asked: Asked<'_>, mut say: impl FnMut(&str)) -> Result<Done, Failed> {
    let Asked { plan, work, .. } = asked;
    let path = path(asked.version)?;
    let wrong = |why: &str| Err(Failed::new(Kind::Arguments, why));
    if plan.stages() == 0 {
        return wrong("the plan has no stage");
    }
    if !asked.door_ca.contains("BEGIN CERTIFICATE") {
        return wrong("the certificate of the door's authority is missing");
    }
    write(&work.join(CA_FILE), asked.door_ca.as_bytes())?;

    // A pod that replaces this one has another, and so other prompts.
    let start = tenir_record::values::Timestamp::now().to_string();
    let began = Instant::now();
    let mut stages = Vec::new();
    let mut raw = String::new();
    let mut ended = Ended::Whole;
    for n in 0..plan.stages() {
        let stage = match stage(asked, (&path, &start), n, &mut raw, &mut say).await {
            Ok(stage) => stage,
            Err(failed) if stages.is_empty() => return Err(failed),
            Err(failed) => {
                say(&format!(
                    "stage {n} says nothing of the model, so the proof ends with the one before it: {}",
                    failed.why
                ));
                ended = Ended::NoFurther;
                break;
            }
        };
        let missed = plan.at(n).zip(&stage).any(|((class, _), m)| {
            let slo = class.traffic.promise.slo();
            slo.is_some_and(|slo| !keeps(m, slo))
        });
        stages.push(stage);
        if missed {
            ended = Ended::Missed;
            break;
        }
    }
    Ok(Done {
        of: plan.of.clone(),
        number: plan.number,
        alone: plan.alone.clone(),
        stages,
        ended,
        seconds: began.elapsed().as_secs(),
        reports: sha256(raw.as_bytes()),
    })
}

/// The path of a version at the door. The version is written by Tenir, and
/// nothing else of the door's may come out of it.
fn path(version: &str) -> Result<String, Failed> {
    let fine = |part: &str| {
        let ok = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
        !part.is_empty() && part.bytes().all(ok)
    };
    let parts = version
        .split_once('/')
        .and_then(|(team, rest)| Some((team, rest.split_once('@')?)));
    match parts {
        Some((team, (model, id))) if [team, model, id].into_iter().all(fine) => {
            Ok(format!("/{version}"))
        }
        _ => Err(Failed::new(
            Kind::Arguments,
            format!("{version:?} is not a version such as growth/answers@5e4673b0"),
        )),
    }
}

/// Sends one stage, all of its classes at once.
async fn stage(
    asked: Asked<'_>,
    (path, start): (&str, &str),
    n: usize,
    raw: &mut String,
    say: &mut impl FnMut(&str),
) -> Result<Vec<Measured>, Failed> {
    let Asked { plan, work, .. } = asked;
    let folder = work.join(n.to_string());
    std::fs::create_dir(&folder).map_err(|e| tenir("make the folder of a stage", &e))?;
    // The kubelet has renewed it since the last stage.
    let token = std::fs::read_to_string(asked.token)
        .map_err(|e| tenir("read the token for the door", &e))?;
    let mut most = 0;
    for (class, stage) in plan.at(n) {
        let reports = folder.join(class.name.as_str());
        let here = Here {
            path,
            token: token.trim(),
            tokenizer: asked.tokenizer,
            reports: &reports.to_string_lossy(),
            start,
        };
        let config = configuration(plan, class.name.as_str(), n, &here)
            .ok_or_else(|| Failed::new(Kind::Tenir, "the plan lacks a stage of its own"))?;
        let file = folder.join(format!("{}.json", class.name));
        write(&file, config.to_string().as_bytes())?;
        most = most.max(stage.most_seconds());
        say(&format!(
            "stage {n}: {} requests of the class {} in {} seconds",
            stage.requests, class.name, stage.seconds
        ));
    }
    write(&folder.join(GO), b"")?;

    let within = Duration::from_secs(most.min(JOB_SECONDS_MOST));
    let mut stage = Vec::new();
    for (class, load) in plan.at(n) {
        let one = folder.join(class.name.as_str());
        ended(&one, class, within, say).await?;
        let report = std::fs::read(one.join(REPORT)).map_err(|e| {
            Failed::new(
                Kind::Unread,
                format!(
                    "the load generator left no report on the class {}: {e}",
                    class.name
                ),
            )
        })?;
        log(&report, class, n, raw, say);
        stage.push(measure(&report, class, load, say)?);
    }
    Ok(stage)
}

fn measure(
    report: &[u8],
    class: &ClassPlan,
    load: &Stage,
    say: &mut impl FnMut(&str),
) -> Result<Measured, Failed> {
    let m = measured(report, class, load)?;
    let kept = m
        .kept
        .map_or(String::new(), |kept| format!(", {kept} within its times"));
    say(&format!(
        "the class {}: {} sent, {} answered{kept}",
        m.class, m.sent, m.answered
    ));
    Ok(m)
}

/// Writes a raw report into the log, on one line. The digest is of these
/// lines, each with its end: `grep '^report ' <log> | shasum -a 256`.
fn log(report: &[u8], class: &ClassPlan, n: usize, raw: &mut String, say: &mut impl FnMut(&str)) {
    let text = String::from_utf8_lossy(report);
    // A line's end is only space in JSON: text has it as `\n`.
    let text: Vec<&str> = text.lines().map(str::trim).collect();
    let line = format!("report {} {n} {}", class.name, text.concat());
    say(&line);
    raw.push_str(&line);
    raw.push('\n');
}

/// Waits until the process of one class has ended, and says so when it ended
/// with an error.
async fn ended(
    one: &Path,
    class: &ClassPlan,
    within: Duration,
    say: &mut impl FnMut(&str),
) -> Result<(), Failed> {
    let began = Instant::now();
    let status = loop {
        match std::fs::read_to_string(one.with_added_extension("exit")) {
            Ok(status) => break status.trim().parse::<i32>().unwrap_or(-1),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(tenir("read how the load generator ended", &e)),
        }
        if began.elapsed() > within {
            return Err(Failed::new(
                Kind::Generator,
                format!(
                    "the load generator was still sending the class {} after {} seconds, the most it may take",
                    class.name,
                    within.as_secs()
                ),
            ));
        }
        tokio::time::sleep(LOOK_EVERY).await;
    };
    if status == 0 {
        return Ok(());
    }
    // It masks the token in what it writes.
    let words = std::fs::read_to_string(one.with_added_extension("log")).unwrap_or_default();
    let words: Vec<&str> = words.lines().collect();
    for line in &words[words.len().saturating_sub(WORDS_LINES)..] {
        say(&format!("load generator: {line}"));
    }
    let how = if status == KILLED {
        "was killed, mostly for want of memory,".to_owned()
    } else {
        format!("ended with the status {status}")
    };
    Err(Failed::new(
        Kind::Generator,
        format!(
            "the load generator {how} while it sent the class {}",
            class.name
        ),
    ))
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), Failed> {
    std::fs::write(path, bytes).map_err(|e| tenir("write into the shared folder", &e))
}

fn tenir(what: &str, error: &std::io::Error) -> Failed {
    Failed::new(Kind::Tenir, format!("Tenir could not {what}: {error}"))
}
