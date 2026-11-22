// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! An evidence bundle: a job's evidence after the secret filter, cut to a
//! size limit. Code collects the evidence; this is the last thing between it
//! and a model.

use serde_json::Value;

use crate::Job;

/// The most a bundle may hold, in bytes of JSON.
pub const LIMIT: usize = 24 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub struct Bundle {
    pub job: Job,
    /// The rules of the secrets that were taken out, once each.
    pub redacted: Vec<String>,
    /// Whether text was cut to fit the limit.
    pub cut: bool,
}

fn filter(value: &mut Value, redacted: &mut Vec<String>) {
    match value {
        Value::String(text) => {
            let filtered = tenir_secrets::filter(text);
            for finding in filtered.findings {
                if !redacted.contains(&finding.rule) {
                    redacted.push(finding.rule);
                }
            }
            *text = filtered.text;
        }
        Value::Array(items) => items.iter_mut().for_each(|v| filter(v, redacted)),
        Value::Object(fields) => fields.values_mut().for_each(|v| filter(v, redacted)),
        _ => {}
    }
}

/// The longest string in the value, for cutting.
fn longest(value: &mut Value) -> Option<&mut String> {
    match value {
        Value::String(text) => Some(text),
        Value::Array(items) => items.iter_mut().filter_map(longest).max_by_key(|s| s.len()),
        Value::Object(fields) => fields
            .values_mut()
            .filter_map(longest)
            .max_by_key(|s| s.len()),
        _ => None,
    }
}

/// Keeps the start and the end of a text, where logs say the most, and
/// says how much was left out.
fn cut(text: &str, keep: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= keep {
        return text.to_owned();
    }
    let head = keep / 3;
    let tail = keep - head;
    let left_out = chars.len() - head - tail;
    format!(
        "{}\n[… {left_out} characters cut …]\n{}",
        chars[..head].iter().collect::<String>(),
        chars[chars.len() - tail..].iter().collect::<String>()
    )
}

/// The job's evidence with every secret taken out, cut to `limit` bytes of
/// JSON by shortening the longest text first.
pub fn bundle(job: &Job, limit: usize) -> Bundle {
    let mut value = serde_json::to_value(job).expect("a job is JSON");
    let mut redacted = Vec::new();
    filter(&mut value, &mut redacted);
    let mut was_cut = false;
    loop {
        let size = value.to_string().len();
        if size <= limit {
            break;
        }
        let Some(text) = longest(&mut value) else {
            break;
        };
        let length = text.chars().count();
        if length <= 64 {
            break;
        }
        let keep = length.saturating_sub(size - limit + 64).max(64);
        // Each cut shortens the text, so the loop ends: one that the
        // marker would make no shorter is left out whole, and one shorter
        // than the marker stays, and ends the cutting.
        let mut shorter = cut(text, keep);
        if shorter.chars().count() >= length {
            shorter = format!("[… {length} characters cut …]");
        }
        if shorter.chars().count() >= length {
            break;
        }
        *text = shorter;
        was_cut = true;
    }
    let job = serde_json::from_value(value).expect("filtering and cutting keep a job's shape");
    Bundle {
        job,
        redacted,
        cut: was_cut,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::ExplainInput;

    /// Many short texts over the limit end with a bundle, not a loop: a
    /// text that cutting would not shorten is not cut.
    #[test]
    fn many_short_texts_over_the_limit_end() {
        let job = Job::Explain(ExplainInput {
            workload: "growth/echo".into(),
            failed_checks: vec!["it exited with 1".into()],
            task_state: (0..200)
                .map(|n| format!("{n:03} {}", "a".repeat(76)))
                .collect(),
            platform_state: Vec::new(),
            recent_changes: Vec::new(),
            diagnosis: None,
        });
        let (sent, got) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sent.send(bundle(&job, 4096));
        });
        // The secret filter's rules take seconds to build in a debug build,
        // and more on CI's runners: the deadline tells a loop that never
        // ends from a slow start, not a fast bundle from a slow one.
        let bundled = got
            .recv_timeout(std::time::Duration::from_secs(120))
            .expect("the bundle ends");
        assert!(bundled.cut);
        let Job::Explain(cut) = &bundled.job else {
            panic!("the job changed")
        };
        assert!(cut.task_state.iter().all(|t| t.chars().count() <= 80));
    }

    #[test]
    fn a_long_log_is_cut_to_the_limit_keeping_its_start_and_its_end() {
        let log = format!("start\n{}\nend", "a line of the log\n".repeat(5000));
        let job = Job::Explain(ExplainInput {
            workload: "growth/echo".into(),
            failed_checks: vec!["it exited with 1".into()],
            task_state: vec![log],
            platform_state: Vec::new(),
            recent_changes: Vec::new(),
            diagnosis: None,
        });
        let bundle = bundle(&job, 4096);
        assert!(bundle.cut);
        assert!(serde_json::to_string(&bundle.job).unwrap().len() <= 4096);
        let Job::Explain(cut) = &bundle.job else {
            panic!("the job changed")
        };
        assert!(cut.task_state[0].starts_with("start\n"));
        assert!(cut.task_state[0].ends_with("\nend"));
        assert!(cut.task_state[0].contains("characters cut"));
        assert_eq!(cut.failed_checks, ["it exited with 1"]);
    }
}
