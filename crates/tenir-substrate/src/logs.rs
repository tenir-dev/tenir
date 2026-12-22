// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! One actor's lines in its worker's log, and the runner's exit record among
//! them (`docs/reference/upstream.md`, The exit record and What a run's log
//! holds).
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

use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use serde_json::Value;
use serde_json::value::RawValue;

/// Where a worker writes an actor's labels. On Google's machines, GKE's
/// nodes among them, Agent Substrate uses the key that Cloud Logging reads.
/// It writes one of the two and takes the other out of what the agent
/// prints, so a line holds only its worker's own.
const LABEL_KEYS: [&str; 2] = ["labels", "logging.googleapis.com/labels"];

/// What the names of the worker's own labels start with. The worker takes
/// such keys out of what the agent prints, at the top of a JSON line and
/// among its labels, so each one in a record is its own.
const RESERVED: &str = "ate.";

/// How long after a worker stamps a record the kubelet's stamp may be. A
/// worker writes a record as soon as it has stamped it.
const STAMPED_WITHIN: jiff::SignedDuration = jiff::SignedDuration::from_secs(60);

/// A record of a worker's log: its keys, each with its value as the worker
/// wrote it, so that a number keeps its digits however long it is.
type Record = BTreeMap<String, Box<RawValue>>;

/// The labels of a record, when it has any.
fn labels(record: &Record) -> Option<Value> {
    LABEL_KEYS.iter().find_map(|key| {
        serde_json::from_str::<Value>(record.get(*key)?.get())
            .ok()
            .filter(Value::is_object)
    })
}

/// A line of a pod's log without the time that the kubelet puts before it
/// when it is asked to, and that time.
pub(crate) fn stamped(line: &str) -> (Option<Timestamp>, &str) {
    line.split_once(' ')
        .and_then(|(at, rest)| Some((Some(at.parse().ok()?), rest)))
        .unwrap_or((None, line))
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

/// The actor's own lines in a worker pod's log, in order, each as the actor
/// printed it as far as the worker's record tells ([`printed`]).
///
/// The log may carry the kubelet's times. They are the lines' times then,
/// since a line of JSON may have a `time` of the agent's own in place of the
/// worker's.
pub fn actor_lines(worker_log: &str, actor: &ActorRef) -> Vec<LogLine> {
    let mut lines: Vec<LogLine> = Vec::new();
    for line in worker_log.lines() {
        let (read_at, record) = stamped(line);
        let Ok(record) = serde_json::from_str::<Record>(record) else {
            continue;
        };
        let Some(labels) = labels(&record).filter(|labels| actor.matches(labels)) else {
            continue;
        };
        let label = |key: &str| labels[key].as_str().unwrap_or_default().to_owned();
        let container = label("ate.actor.container.name");
        let message = if container.is_empty() {
            // Agent Substrate's own record of the actor.
            text(&record, "message")
        } else {
            Some(printed(&record, &labels, read_at))
        };
        let Some(message) = message else {
            continue;
        };
        let written_at = text(&record, "time");
        let time = read_at
            .or_else(|| worker_time(written_at.as_deref()?))
            .map(|at| format!("{at:.9}"))
            // Without either, a line comes right after the one before it.
            .or_else(|| lines.last().map(|line| line.time.clone()))
            .unwrap_or_default();
        let line = |message: &str| LogLine {
            time: time.clone(),
            message: message.to_owned(),
            actor: label("ate.actor.uid"),
            container: container.clone(),
        };
        match joined_record(&message) {
            Some((last, record)) => lines.extend([line(last), line(record)]),
            None => lines.push(line(&message)),
        }
    }
    lines
}

/// The text at a key of a record, when it holds text.
fn text(record: &Record, key: &str) -> Option<String> {
    serde_json::from_str(record.get(key)?.get()).ok()
}

/// The line that an actor's container printed, from the worker's record of
/// it (Agent Substrate's `internal/actorlog/logger.go`, `WrapContainerLogs`,
/// at the version the pack pins).
///
/// The worker puts a line in a record of its own, as its `message`, beside
/// the time and the actor's labels. A line that is a JSON object is the
/// record itself: the worker adds its labels to the object's, and a `time`
/// when it has none. So such a line is the record without what the worker
/// added. The worker keeps neither the order of the keys nor the spaces
/// between them; the line comes back with its keys sorted and no spaces.
///
/// Two of the worker's additions can look like the agent's own:
///
/// - A `time` that has the form of the worker's and is as recent as the
///   record is taken for the worker's.
/// - An object that holds a text `message` alone, or beside such a `time`,
///   has the record of a plain line, and is read as one.
fn printed(record: &Record, labels: &Value, read_at: Option<Timestamp>) -> String {
    let own_labels: serde_json::Map<String, Value> = labels
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| !key.starts_with(RESERVED))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    let time = text(record, "time").and_then(|time| worker_time(&time));
    if own_labels.is_empty()
        && record.len() == 3
        && let Some(message) = text(record, "message")
        && (is_runner_record(&message) || (time.is_some() && is_plain(&message)))
    {
        return message;
    }
    let added = time.is_some_and(|time| {
        read_at.is_none_or(|at| at.duration_since(time).abs() <= STAMPED_WITHIN)
    });
    let mut own: BTreeMap<&str, String> = record
        .iter()
        .filter(|(key, _)| !LABEL_KEYS.contains(&key.as_str()) && !(added && *key == "time"))
        .map(|(key, value)| (key.as_str(), unescaped(value.get())))
        .collect();
    if !own_labels.is_empty() {
        // On Google's machines too, where the worker moves them to its key.
        own.insert(LABEL_KEYS[0], Value::Object(own_labels).to_string());
    }
    let fields: Vec<String> = own
        .iter()
        .map(|(key, value)| format!("{}:{value}", Value::from(*key)))
        .collect();
    format!("{{{}}}", fields.join(","))
}

/// Whether the worker would put this text in a record of its own: it does so
/// with a line that has something in it and is not a JSON object.
fn is_plain(text: &str) -> bool {
    !text.is_empty() && !text.contains('\n') && serde_json::from_str::<Record>(text).is_err()
}

/// A record's time, when it has the form the worker writes: Go's
/// `RFC3339Nano`, which ends a fraction at its last digit that is not zero.
/// A worker's clock counts nanoseconds, so a time to the millisecond or the
/// second is not the worker's but once in a million lines.
fn worker_time(text: &str) -> Option<Timestamp> {
    let (_, fraction) = text.split_once('.')?;
    let digits = fraction
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(fraction.len());
    let (fraction, zone) = fraction.split_at(digits);
    // Go writes UTC as `Z`.
    let of_go = (4..=9).contains(&digits) && !fraction.ends_with('0') && zone != "+00:00";
    of_go.then(|| text.parse().ok())?
}

/// A JSON value as the worker wrote it, with `<`, `>` and `&` as themselves:
/// Go's encoder escapes them, whichever way the agent wrote them.
fn unescaped(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    let mut rest = json;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let (known, len) = match rest.get(..6) {
            Some("\\u003c") => ("<", 6),
            Some("\\u003e") => (">", 6),
            Some("\\u0026") => ("&", 6),
            // Any other escape stays, its next character with it.
            _ => (&rest[..2], 2),
        };
        out.push_str(known);
        rest = &rest[len..];
    }
    out.push_str(rest);
    out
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
/// runner can record that the command started after the command's first
/// lines, so the lines before that record count too.
pub fn output(lines: &[LogLine], found: &ExitLines) -> String {
    output_lines(&lines[..found.ended])
        .map(|l| l.message.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The lines of the agent's output among an actor's lines, in their order:
/// without the runner's records, gVisor's and Agent Substrate's own. The
/// rule of [`output`], for lines that hold no exit record yet.
///
/// The agent may log in the runner's format, or in gVisor's. A line in the
/// runner's is the runner's when it holds one of [`RUNNER_MESSAGES`]. gVisor
/// logs while it sets the sandbox up, before the runner's first record, and
/// each of its commands after that starts with a banner: a line in its
/// format is gVisor's before that record, and later when it carries the
/// number of a command between its banner and its end.
pub fn output_lines(lines: &[LogLine]) -> impl Iterator<Item = &LogLine> {
    let mut set_up: BTreeSet<&str> = BTreeSet::new();
    let mut commands: BTreeSet<(&str, &str)> = BTreeSet::new();
    lines.iter().filter(move |line| {
        if line.container.is_empty() || line.container == SANDBOX {
            return false;
        }
        if is_runner_record(&line.message) {
            set_up.insert(&line.actor);
            return false;
        }
        let Some((number, said)) = gvisor_log(&line.message) else {
            return true;
        };
        let command = (line.actor.as_str(), number);
        if said.contains("**** gVisor ****") {
            commands.insert(command);
        }
        let running = commands.contains(&command);
        if said.starts_with("Exiting with status") {
            commands.remove(&command);
        }
        !running && set_up.contains(line.actor.as_str())
    })
}

/// The container of gVisor's sandbox, beside the actor's own.
const SANDBOX: &str = "_sandbox";

/// The AX commit that [`RUNNER_MESSAGES`] was read at.
pub const RUNNER_MESSAGES_AT: &str = "28c414720e32";

/// Every message that AX's runner logs, from its code: `cmd/ax-task-runner`,
/// `runner`, `internal/metadata` and `internal/workspace`. Read them again
/// when the AX pack moves: a message that is missing here shows in the
/// output of every task.
const RUNNER_MESSAGES: [&str; 29] = [
    "creating ax state directory",
    "executing workspace maiden run setup",
    "failed to initialize guest gRPC server",
    "failed to link git-askpass",
    "failed to write state file",
    "git operation failed, will retry",
    "guest services disabled; set spec.debug: true on the Task to enable ax ssh",
    "guest services enabled (spec.debug is true)",
    "initializing AX task runner",
    "initializing and fetching git repo",
    "maiden run workspace setup completed successfully",
    "metadata server error",
    "metadata server started",
    "migrating legacy workspace marker",
    "no task command specified; serving metadata until stopped",
    "prepared skills directory; registry skill download not implemented yet",
    "probe and guest server error",
    "probe and guest server started",
    "running workspace setup command",
    "shutting down metadata server",
    "started task command",
    "stopping task command",
    "task command completed successfully",
    "task command did not exit within grace period; killing",
    "task command exited with error",
    "task runner failed",
    "workspace already initialized; skipping maiden run setup",
    "workspace maiden run setup marked ready",
    "wrote inlined workspace file",
];

/// Whether a line is one of the runner's records, from Go's text log
/// handler: it has a time, a level and a message of the runner's.
fn is_runner_record(text: &str) -> bool {
    slog_fields(text).is_some_and(|fields| {
        let has = |key: &str| fields.iter().any(|(k, _)| k == key);
        has("time")
            && has("level")
            && fields
                .iter()
                .any(|(k, v)| k == "msg" && RUNNER_MESSAGES.contains(&v.as_str()))
    })
}

/// The end of a line that the agent did not end, and the runner's record
/// that the worker read on the same line: the runner and its command write
/// to one stream, so what a command prints last without a newline is
/// followed at once by the record of its exit.
fn joined_record(text: &str) -> Option<(&str, &str)> {
    if is_runner_record(text) {
        return None;
    }
    text.match_indices("time=").find_map(|(at, _)| {
        let (last, record) = text.split_at(at);
        let time = record.strip_prefix("time=")?.split(' ').next()?;
        let whole = time.parse::<Timestamp>().is_ok() && is_runner_record(record);
        whole.then_some((last, record))
    })
}

/// The number of the process and the text of a line in gVisor's format,
/// which it writes in the actor's container as it sets the sandbox up:
/// `I1123 16:09:47.343126  53 cli.go:282] …`.
fn gvisor_log(text: &str) -> Option<(&str, &str)> {
    let (head, said) = text.split_once("] ")?;
    let mut parts = head.split_whitespace();
    let (stamp, _clock, number, source) =
        (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    let mut stamp = stamp.chars();
    let is_log = matches!(stamp.next(), Some('I' | 'W' | 'E' | 'F'))
        && stamp.clone().count() == 4
        && stamp.all(|c| c.is_ascii_digit())
        && parts.next().is_none()
        && source.contains(".go:");
    is_log.then_some((number, said))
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

    /// A Go task may log with the library AX's runner logs with, or as
    /// Kubernetes and gVisor do. Those lines are its own.
    #[test]
    fn the_output_keeps_what_the_agent_logs_in_the_runner_s_or_gvisor_s_format() {
        let line = |message: &str| LogLine {
            time: String::new(),
            message: message.into(),
            actor: "a".into(),
            container: "guest".into(),
        };
        let own = [
            r#"time=2026-11-23T16:09:48.543Z level=INFO msg="fetched the notes" n=3"#,
            "I1123 16:09:48.543126       8 main.go:28] fetched the notes",
            "W1123 16:09:48.543127     300 main.go:29] none for today",
        ];
        let lines = [
            line("I1123 16:09:46.471102     141 config.go:661] Platform: systrap"),
            line(
                r#"time=2026-11-23T16:09:46.543Z level=INFO msg="initializing AX task runner" port=80"#,
            ),
            line(own[0]),
            line(own[1]),
            // gVisor sets the sandbox up again, as when Agent Substrate
            // resumes a saved actor.
            line(
                "I1123 16:09:47.471048     300 cli.go:282] **************** gVisor ****************",
            ),
            line("I1123 16:09:47.471102     300 config.go:661] Platform: systrap"),
            line("I1123 16:09:47.472230     300 cli.go:323] Exiting with status: 0"),
            line(own[2]),
        ];
        let kept: Vec<&str> = output_lines(&lines).map(|l| l.message.as_str()).collect();
        assert_eq!(kept, own);
    }

    /// What the agent prints last without a newline is on one line with the
    /// runner's record of its exit, since both write to one stream.
    #[test]
    fn an_exit_record_after_an_unfinished_line_counts_and_the_line_stays() {
        let t = "tenir-test-90145-tmpl-0a312e49";
        let u = "37f96da5-1835-4c8e-9651-f7f728941ae0";
        let log = [
            line(u, t, r#"time=2026-11-17T13:21:28.183Z level=INFO msg="started task command" pid=9 command=[agent]"#),
            line(u, t, r#"{"n":1}time=2026-11-17T13:21:28.184Z level=ERROR msg="task command exited with error" pid=9 exitCode=3 error="exit status 3""#),
        ]
        .join("\n");
        let lines = actor_lines(&log, &actor());
        let found = exit_lines(&lines, &SPEC).expect("the exit record");
        assert_eq!(found.exit, Exit { pid: 9, code: 3 });
        assert_eq!(output(&lines, &found), r#"{"n":1}"#);
        // A line that only speaks of the time is whole.
        let said = r#"it took time=3s level=INFO msg="task command exited with error" pid=9"#;
        let lines = actor_lines(&line(u, t, said), &actor());
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].message, said);
    }

    /// One line of JSON, through the worker: the record it makes of it.
    fn json(record: &str) -> Vec<LogLine> {
        let t = "tenir-test-90145-tmpl-0a312e49";
        let labels = serde_json::json!({ "ate.actor.container.name": "guest",
            "ate.actor.uid": "u", "ate.atespace": "default", "ate.template.name": t });
        let labels = labels.to_string();
        let own = labels.trim_start_matches('{').trim_end_matches('}');
        actor_lines(&record.replace("ATE", own), &actor())
    }

    #[test]
    fn a_time_that_the_worker_could_not_have_added_is_the_agent_s() {
        for own in [
            // To the second and to the millisecond, as most loggers write.
            r#""2026-11-17T13:21:28Z""#,
            r#""2026-11-17T13:21:28.183Z""#,
            // Python's form of UTC.
            r#""2026-11-17T13:21:28.183456+00:00""#,
            // In the worker's form, and of another day.
            r#""2026-11-16T13:21:28.183736256Z""#,
            r#""noon""#,
            "1795440088",
            "null",
        ] {
            let lines = json(&format!(
                r#"2026-11-17T13:21:28.183800000Z {{"a":1,"labels":{{ATE}},"time":{own}}}"#
            ));
            assert_eq!(lines[0].message, format!(r#"{{"a":1,"time":{own}}}"#));
            assert_eq!(lines[0].time, "2026-11-17T13:21:28.183800000Z");
        }
        let lines = json(
            r#"2026-11-17T13:21:28.183800000Z {"a":1,"labels":{ATE},"time":"2026-11-17T13:21:28.183736256Z"}"#,
        );
        assert_eq!(lines[0].message, r#"{"a":1}"#);
    }

    /// On Google's machines the worker moves the agent's own labels under
    /// its key: they come back under theirs.
    #[test]
    fn the_agent_s_own_labels_come_back_without_the_worker_s() {
        for key in LABEL_KEYS {
            let lines = json(&format!(
                r#"{{"a":1,"{key}":{{"app":"notes",ATE}},"time":"2026-11-17T13:21:28.183736256Z"}}"#
            ));
            assert_eq!(lines[0].message, r#"{"a":1,"labels":{"app":"notes"}}"#);
        }
    }

    /// Without the kubelet's times, a line whose `time` is the agent's own
    /// keeps its place.
    #[test]
    fn a_line_with_a_time_of_its_own_keeps_its_place() {
        let t = "tenir-test-90145-tmpl-0a312e49";
        let log = [
            line("u", t, "before"),
            r#"{"labels":{"ate.actor.container.name":"guest","ate.actor.uid":"u","ate.atespace":"default","ate.template.name":"tenir-test-90145-tmpl-0a312e49"},"time":"1999-01-01T00:00:00Z"}"#.to_owned(),
            line("u", t, "after"),
        ]
        .join("\n");
        let lines = actor_lines(&log, &actor());
        assert_eq!(lines[1].message, r#"{"time":"1999-01-01T00:00:00Z"}"#);
        assert_eq!(lines[1].time, lines[0].time);
        assert!(lines[1].time <= lines[2].time);
    }
}
