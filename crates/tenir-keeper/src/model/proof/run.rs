// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir model-proof`: tells the load generator beside it what to send, one
//! stage after another, reads its reports, and says what they say.

use std::path::Path;
use std::time::Duration;

use tenir_packs::render::model_proof::load::{ClassPlan, Here, Stage, configuration, sha256};
use tenir_packs::render::model_proof::{CA_FILE, GO, NOT_READY, Plan};
use tenir_record::values::Timestamp;
use tokio::time::Instant;

use super::report::{Done, Ended, Failed, Kind, Measured, Sent, Without, measured};
use super::verdict::keeps;

/// How often it looks whether the load generator is done.
const LOOK_EVERY: Duration = Duration::from_millis(500);

/// The report on a process's one stage, in the folder it was given.
const REPORT: &str = "stage_0_lifecycle_metrics.json";
/// When each of its requests was due, sent and done.
const TIMES: &str = "per_request_lifecycle_metrics.json";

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
    let mut stages: Vec<Sent> = Vec::new();
    let mut without = Vec::new();
    let mut raw = String::new();
    let mut ended = Ended::Whole;
    for n in 0..plan.stages() {
        let stage = match stage(asked, (&path, &start), n, &mut raw, &mut say).await {
            Ok((stage, left)) => {
                without.extend(left);
                stage
            }
            Err(failed) if stages.is_empty() => return Err(failed),
            Err(failed) => {
                say(&format!(
                    "stage {} says nothing of the model, so the proof ends with the one before it: {}",
                    n + 1,
                    failed.why
                ));
                ended = Ended::NoFurther;
                break;
            }
        };
        let missed = stage.classes.iter().any(|m| {
            let class = plan.at(n).find(|(class, _)| class.name == m.class);
            let slo = class.and_then(|(class, _)| class.traffic.promise.slo());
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
        without,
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

/// Sends one stage, all of its classes at once. A class that promises nothing
/// and was sent beside others is left out when it has no result: it is no
/// reason to throw theirs away.
async fn stage(
    asked: Asked<'_>,
    (path, start): (&str, &str),
    n: usize,
    raw: &mut String,
    say: &mut impl FnMut(&str),
) -> Result<(Sent, Vec<Without>), Failed> {
    let Asked { plan, work, .. } = asked;
    // People count from one, and so do the entry and the log.
    let folder = work.join((n + 1).to_string());
    std::fs::create_dir(&folder).map_err(|e| tenir("make the folder of a stage", &e))?;
    // The kubelet has renewed it since the last stage.
    let token = std::fs::read_to_string(asked.token)
        .map_err(|e| tenir("read the token for the door", &e))?;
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
        say(&format!(
            "stage {}: {} requests of the class {} in {} seconds, once {} tokens of prompts are made",
            n + 1,
            stage.requests,
            class.name,
            stage.seconds,
            stage.tokens
        ));
    }
    // It is there whole or not at all.
    let part = folder.join(format!("{GO}.part"));
    write(&part, plan.ready_within(n).to_string().as_bytes())?;
    std::fs::rename(&part, folder.join(GO)).map_err(|e| tenir("begin a stage", &e))?;
    let told = whole_seconds(jiff::Timestamp::now());

    let until = Instant::now() + Duration::from_secs(plan.stage_most_seconds(n));
    let mut stage = Vec::new();
    let mut without = Vec::new();
    // The last to be ready is when all begin.
    let (mut began, mut ended) = (None, None);
    for (class, load) in plan.at(n) {
        let one = folder.join(class.name.as_str());
        match measure(&one, (class, load), (n, until), raw, say).await {
            Ok(measured) => {
                began = began.max(modified(&one, "made"));
                ended = ended.max(modified(&one, "exit"));
                stage.push(measured);
            }
            Err(failed) if plan.alone.is_none() && class.traffic.promise.slo().is_none() => {
                say(&format!(
                    "the class {} promises nothing, so the others are judged without it: {}",
                    class.name, failed.why
                ));
                without.push(Without {
                    class: class.name.clone(),
                    kind: failed.kind,
                    why: failed.why,
                });
            }
            Err(failed) => return Err(failed),
        }
    }
    let sent = Sent {
        began: began.unwrap_or(told),
        ended: ended.unwrap_or_else(|| whole_seconds(jiff::Timestamp::now())),
        classes: stage,
    };
    Ok((sent, without))
}

/// When a file of one class was written, by its ending.
fn modified(one: &Path, ending: &str) -> Option<Timestamp> {
    let file = std::fs::metadata(one.with_added_extension(ending)).ok()?;
    let at = jiff::Timestamp::try_from(file.modified().ok()?).ok()?;
    Some(whole_seconds(at))
}

/// A time in the result, which has to be short.
fn whole_seconds(at: jiff::Timestamp) -> Timestamp {
    Timestamp::from_jiff(jiff::Timestamp::from_second(at.as_second()).unwrap_or(at))
}

/// Waits for the process of one class, and reads what it measured.
async fn measure(
    one: &Path,
    (class, load): (&ClassPlan, &Stage),
    (n, until): (usize, Instant),
    raw: &mut String,
    say: &mut impl FnMut(&str),
) -> Result<Measured, Failed> {
    ended(one, class, until, say).await?;
    let left = |name: &str| {
        std::fs::read(one.join(name)).map_err(|e| {
            Failed::new(
                Kind::Unread,
                format!(
                    "the load generator left no report on the class {}: {e}",
                    class.name
                ),
            )
        })
    };
    let report = left(REPORT)?;
    log(&report, class, n, raw, say);
    let m = measured(&report, &left(TIMES)?, class, load)?;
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
    let line = format!("report {} {} {}", class.name, n + 1, text.concat());
    say(&line);
    raw.push_str(&line);
    raw.push('\n');
}

/// Waits until the process of one class has ended, and says so when it ended
/// with an error.
async fn ended(
    one: &Path,
    class: &ClassPlan,
    until: Instant,
    say: &mut impl FnMut(&str),
) -> Result<(), Failed> {
    let status = loop {
        match std::fs::read_to_string(one.with_added_extension("exit")) {
            Ok(status) => break status.trim().parse::<i32>().unwrap_or(-1),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(tenir("read how the load generator ended", &e)),
        }
        if Instant::now() > until {
            return Err(Failed::new(
                Kind::Generator,
                format!(
                    "the load generator was still sending the class {} when the time of its stage was over",
                    class.name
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
    let how = match status {
        KILLED => "was killed, mostly for want of memory,".to_owned(),
        NOT_READY => "was not ready in its time, which is mostly for making prompts,".to_owned(),
        _ => format!("ended with the status {status}"),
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
