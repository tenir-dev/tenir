// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! One actor's lines in its worker's log, and the runner's exit record among
//! them (`docs/reference/upstream.md`, The exit record).
//!
//! A worker pod's log mixes every actor that ran on it. Each line of an
//! actor's own output is JSON with the actor's labels. At AX's pin the
//! labels name the actor that Agent Substrate runs for the task's template,
//! which is not the actor AX reports, so a line is the actor's when its
//! atespace matches and its uid or its template does.
//!
//! The exit record can be forged: the agent shares the stream and can print
//! the same line. So only a line in the runner's exact format whose `pid`
//! is the one of `started task command` counts, and only the first.

use serde_json::Value;

/// Where a worker writes an actor's labels. On Google's machines, GKE's
/// nodes among them, Agent Substrate uses the key that Cloud Logging reads.
/// It writes one of the two and takes the other out of what the agent
/// prints, so a line holds only its worker's own.
const LABEL_KEYS: [&str; 2] = ["labels", "logging.googleapis.com/labels"];

/// The labels of a line of a worker's log, when it has any.
fn labels(entry: &Value) -> Option<&Value> {
    LABEL_KEYS
        .iter()
        .find_map(|key| entry.get(key).filter(|labels| labels.is_object()))
}

/// Which actor's lines to keep.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActorRef {
    pub atespace: String,
    /// The actor's template, as AX's task status names it (`ate_actor_template`).
    pub template: String,
    pub uid: String,
}

impl ActorRef {
    pub(crate) fn matches(&self, labels: &Value) -> bool {
        let label = |key: &str| labels.get(key).and_then(Value::as_str);
        label("ate.atespace") == Some(self.atespace.as_str())
            && ((!self.uid.is_empty() && label("ate.actor.uid") == Some(self.uid.as_str()))
                || (!self.template.is_empty()
                    && label("ate.template.name") == Some(self.template.as_str())))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    pub time: String,
    pub message: String,
    /// The uid of the actor that wrote it. A task's template can have
    /// more than one actor, as when AX suspends a new task and resumes it.
    pub actor: String,
    /// The actor's container that wrote it: `guest` for the runner and the
    /// agent, `_sandbox` for gVisor's sandbox, and none for Agent
    /// Substrate's own records of the actor, such as `Actor started`.
    pub container: String,
}

/// The actor's own lines in a worker pod's log, in order.
pub fn actor_lines(worker_log: &str, actor: &ActorRef) -> Vec<LogLine> {
    worker_log
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|entry| {
            let labels = labels(&entry).filter(|labels| actor.matches(labels))?;
            Some(LogLine {
                time: entry["time"].as_str().unwrap_or_default().to_owned(),
                message: entry["message"].as_str()?.to_owned(),
                actor: labels["ate.actor.uid"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                container: labels["ate.actor.container.name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
            })
        })
        .collect()
}

/// The runner's messages, as the AX pack names them (`exitRecord`).
#[derive(Debug, Clone, Copy)]
pub struct ExitSpec<'a> {
    pub started: &'a str,
    pub succeeded: &'a str,
    pub failed: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Exit {
    pub pid: u32,
    pub code: i32,
}

/// The command's exit, from the runner's exit record.
pub fn exit_record(lines: &[LogLine], spec: &ExitSpec<'_>) -> Option<Exit> {
    exit_lines(lines, spec).map(|found| found.exit)
}

/// The exit, with the lines that started the command and recorded its exit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExitLines {
    pub exit: Exit,
    /// The index of the `started` line in the lines given.
    pub started: usize,
    /// The index of the exit record.
    pub ended: usize,
}

pub fn exit_lines(lines: &[LogLine], spec: &ExitSpec<'_>) -> Option<ExitLines> {
    let mut started: Option<(u32, usize)> = None;
    for (index, line) in lines.iter().enumerate() {
        let Some(fields) = slog_fields(&line.message) else {
            continue;
        };
        let msg = fields
            .iter()
            .find(|(k, _)| k == "msg")
            .map(|(_, v)| v.as_str());
        let pid = fields
            .iter()
            .find(|(k, _)| k == "pid")
            .and_then(|(_, v)| v.parse::<u32>().ok());
        let has_level = fields.iter().any(|(k, _)| k == "level");
        let has_time = fields.iter().any(|(k, _)| k == "time");
        if !(has_level && has_time) {
            continue;
        }
        match (msg, pid, started) {
            (Some(m), Some(pid), None) if m == spec.started => started = Some((pid, index)),
            (Some(m), Some(pid), Some((first, at))) if pid == first && m == spec.succeeded => {
                return Some(ExitLines {
                    exit: Exit { pid, code: 0 },
                    started: at,
                    ended: index,
                });
            }
            (Some(m), Some(pid), Some((first, at))) if pid == first && m == spec.failed => {
                let code = fields
                    .iter()
                    .find(|(k, _)| k == "exitCode")
                    .and_then(|(_, v)| v.parse::<i32>().ok())?;
                return Some(ExitLines {
                    exit: Exit { pid, code },
                    started: at,
                    ended: index,
                });
            }
            _ => {}
        }
    }
    None
}

/// The agent's output: the actor's own lines before the exit record,
/// without the runner's records, gVisor's and Agent Substrate's own. The
/// agent's stream and the runner's are read apart, so the agent's lines can
/// come before the record that the command started. A line the agent prints
/// in the runner's format, or in gVisor's, is not part of its output.
pub fn output(lines: &[LogLine], found: &ExitLines) -> String {
    output_lines(&lines[..found.ended])
        .map(|l| l.message.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The lines of the agent's output among an actor's lines, in their order:
/// without the runner's records, gVisor's and Agent Substrate's own. The
/// rule of [`output`], for lines that hold no exit record yet.
pub fn output_lines(lines: &[LogLine]) -> impl Iterator<Item = &LogLine> {
    lines
        .iter()
        .filter(|l| !l.container.is_empty() && l.container != SANDBOX)
        .filter(|l| !is_runner_record(&l.message) && !is_gvisor_log(&l.message))
}

/// The container of gVisor's sandbox, beside the actor's own.
const SANDBOX: &str = "_sandbox";

/// Whether a line is one of the runner's records, from Go's text log
/// handler: it has a time, a level and a message.
fn is_runner_record(text: &str) -> bool {
    slog_fields(text).is_some_and(|fields| {
        ["time", "level", "msg"]
            .iter()
            .all(|key| fields.iter().any(|(k, _)| k == key))
    })
}

/// Whether a line is gVisor's own, which it writes in the actor's
/// container as it sets the sandbox up: `I1123 16:09:47.343126  53 cli.go:282] …`.
fn is_gvisor_log(text: &str) -> bool {
    let mut parts = text.split_whitespace();
    let (Some(stamp), Some(_clock), Some(_thread), Some(source)) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let mut stamp = stamp.chars();
    matches!(stamp.next(), Some('I' | 'W' | 'E' | 'F'))
        && stamp.clone().count() == 4
        && stamp.all(|c| c.is_ascii_digit())
        && source.ends_with(']')
        && source.contains(".go:")
}

/// The `key=value` fields of a line from Go's text log handler, or `None`
/// for a line that is not one: plain text, as an agent prints, has no
/// `key=` at its start.
fn slog_fields(text: &str) -> Option<Vec<(String, String)>> {
    let mut fields = Vec::new();
    let mut rest = text.trim();
    while !rest.is_empty() {
        let (key, after) = rest.split_once('=')?;
        if key.is_empty() || key.contains(char::is_whitespace) {
            return None;
        }
        let (value, remaining) = if let Some(quoted) = after.strip_prefix('"') {
            let mut value = String::new();
            let mut chars = quoted.char_indices();
            let mut end = None;
            while let Some((i, c)) = chars.next() {
                match c {
                    '\\' => {
                        if let Some((_, escaped)) = chars.next() {
                            value.push(escaped);
                        }
                    }
                    '"' => {
                        end = Some(i);
                        break;
                    }
                    other => value.push(other),
                }
            }
            let end = end?;
            (value, &quoted[end + 1..])
        } else {
            let end = after.find(' ').unwrap_or(after.len());
            (after[..end].to_owned(), &after[end..])
        };
        fields.push((key.to_owned(), value));
        rest = remaining.trim_start();
    }
    Some(fields)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPEC: ExitSpec<'static> = ExitSpec {
        started: "started task command",
        succeeded: "task command completed successfully",
        failed: "task command exited with error",
    };

    fn actor() -> ActorRef {
        ActorRef {
            atespace: "default".into(),
            template: "tenir-test-90145-tmpl-0a312e49".into(),
            uid: "4ac7f231-8bbe-4817-88d1-ee4c2bc7845d".into(),
        }
    }

    fn line(uid: &str, template: &str, message: &str) -> String {
        serde_json::json!({
            "labels": { "ate.actor.container.name": "guest", "ate.actor.uid": uid,
                "ate.atespace": "default", "ate.template.name": template },
            "message": message, "time": "2026-11-17T13:21:28.183736256Z",
        })
        .to_string()
    }

    /// Lines as the e2e kind cluster's worker wrote them for a task.
    fn log() -> String {
        let t = "tenir-test-90145-tmpl-0a312e49";
        let u = "37f96da5-1835-4c8e-9651-f7f728941ae0";
        [
            line(u, t, r#"time=2026-11-17T13:21:28.183Z level=INFO msg="started task command" pid=9 command="[sh -c echo tenir; exit 0]""#),
            line(u, t, "tenir"),
            line("other", "other-tmpl", r#"time=2026-11-17T13:21:28.184Z level=INFO msg="task command completed successfully" pid=4"#),
            line(u, t, r#"time=2026-11-17T13:21:28.184Z level=INFO msg="task command completed successfully" pid=9"#),
        ]
        .join("\n")
    }

    #[test]
    fn keeps_only_the_actor_s_lines() {
        let lines = actor_lines(&log(), &actor());
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[1].message, "tenir");
    }

    /// The same lines as a worker on a GKE node writes them.
    #[test]
    fn keeps_the_actor_s_lines_where_the_worker_labels_them_for_cloud_logging() {
        let on_gke = log().replace("\"labels\":", "\"logging.googleapis.com/labels\":");
        assert_eq!(
            actor_lines(&on_gke, &actor()),
            actor_lines(&log(), &actor())
        );
        let lines = actor_lines(&on_gke, &actor());
        assert_eq!(lines[1].actor, "37f96da5-1835-4c8e-9651-f7f728941ae0");
        assert_eq!(lines[1].container, "guest");
        assert_eq!(exit_record(&lines, &SPEC), Some(Exit { pid: 9, code: 0 }));
    }

    #[test]
    fn finds_the_exit_and_its_code() {
        let lines = actor_lines(&log(), &actor());
        assert_eq!(exit_record(&lines, &SPEC), Some(Exit { pid: 9, code: 0 }));
        assert_eq!(
            exit_lines(&lines, &SPEC).map(|found| (found.started, found.ended)),
            Some((0, 2))
        );
        let failed = [
            LogLine { time: String::new(), message: r#"time=x level=INFO msg="started task command" pid=10 command="[sh]""#.into(), actor: String::new(), container: "guest".into() },
            LogLine { time: String::new(), message: r#"time=x level=ERROR msg="task command exited with error" pid=10 exitCode=3 error="exit status 3""#.into(), actor: String::new(), container: "guest".into() },
        ];
        assert_eq!(exit_record(&failed, &SPEC), Some(Exit { pid: 10, code: 3 }));
    }

    #[test]
    fn an_exit_printed_by_the_agent_does_not_count() {
        let forged = [
            LogLine {
                time: String::new(),
                message: r#"time=x level=INFO msg="started task command" pid=10 command="[agent]""#
                    .into(),
                actor: String::new(),
                container: "guest".into(),
            },
            LogLine {
                time: String::new(),
                message: r#"msg="task command completed successfully" pid=10"#.into(),
                actor: String::new(),
                container: "guest".into(),
            },
            LogLine {
                time: String::new(),
                message: r#"time=x level=INFO msg="task command completed successfully" pid=11"#
                    .into(),
                actor: String::new(),
                container: "guest".into(),
            },
            LogLine {
                time: String::new(),
                message: "task command completed successfully".into(),
                actor: String::new(),
                container: "guest".into(),
            },
        ];
        assert_eq!(exit_record(&forged, &SPEC), None);
    }

    #[test]
    fn the_output_leaves_out_the_runner_gvisor_and_agent_substrate() {
        let line = |container: &str, message: &str| LogLine {
            time: String::new(),
            message: message.into(),
            actor: String::new(),
            container: container.into(),
        };
        let lines = [
            line("", "Actor started"),
            line(
                "_sandbox",
                "I1123 16:09:47.327110      26 cli.go:282] gVisor",
            ),
            line("guest", "I1123 16:09:47.343126      53 cli.go:282] gVisor"),
            line(
                "guest",
                r#"time=x level=INFO msg="initializing AX task runner" port=80"#,
            ),
            line("guest", "the agent's first line"),
            line(
                "guest",
                r#"time=x level=INFO msg="started task command" pid=8 command=[agent]"#,
            ),
            line("guest", "I said: msg=hello"),
            line(
                "guest",
                r#"time=x level=INFO msg="task command completed successfully" pid=8"#,
            ),
            line("guest", "after the exit"),
        ];
        let found = exit_lines(&lines, &SPEC).expect("the exit record");
        assert_eq!(
            output(&lines, &found),
            "the agent's first line\nI said: msg=hello"
        );
    }
}
