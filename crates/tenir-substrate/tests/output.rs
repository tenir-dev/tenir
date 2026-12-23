// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A run's output, from a worker's log as Agent Substrate wrote it on the
//! suite's kind cluster on 2026-11-23, for the first actor of a task that
//! AX suspended and resumed. The agent printed its two lines 44 ms before
//! the runner's record that it started the command: the agent's stream and
//! the runner's are read apart, so their order in the log is not the order
//! in which they were written.

use tenir_substrate::{ActorRef, ExitSpec, actor_lines, exit_lines, output};

const SPEC: ExitSpec<'static> = ExitSpec {
    started: "started task command",
    succeeded: "task command completed successfully",
    failed: "task command exited with error",
};

#[test]
fn the_output_is_the_agent_s_lines_whatever_order_the_streams_arrive_in() {
    let log = include_str!("fixtures/output-before-start.log");
    let actor = ActorRef {
        atespace: "growth".into(),
        template: "echo-s91f434-20261123t160946-d0d8-tmpl-5b8411c2".into(),
        uid: "cfe43292-542b-4a07-b0e0-6b536bf3fd83".into(),
    };
    // In time order, as the keeper keeps them.
    let mut lines = actor_lines(log, &actor);
    lines.sort_by(|a, b| a.time.cmp(&b.time));
    let found = exit_lines(&lines, &SPEC).expect("the runner's exit record");
    assert_eq!(found.exit.code, 0);
    assert_eq!(
        output(&lines, &found),
        "# Result\nThe goal was: Write the release notes"
    );
}

/// One line of each kind that a task prints, from the worker's record of
/// them: `task-lines.txt` is what the task wrote, byte for byte, and
/// `task-lines.log` what became of it in AX's own runner, at the commit the
/// AX pack pins, and Agent Substrate's own `WrapContainerLogs`, at v1.0.1,
/// joined by one pipe as in a sandbox. The kubelet's times were added.
#[test]
fn a_task_s_lines_come_back_as_it_printed_them() {
    let log = include_str!("fixtures/task-lines.log");
    let actor = ActorRef {
        atespace: "growth".into(),
        template: "lines--1-tmpl-1".into(),
        uid: String::new(),
    };
    let lines = actor_lines(log, &actor);
    let found = exit_lines(&lines, &SPEC).expect("the runner's exit record");
    assert_eq!(found.exit.code, 0);
    let output = output(&lines, &found);
    let read: Vec<&str> = output.split('\n').collect();

    // The lines that the worker's record does not hold as they were.
    let changed = [
        // It writes no record of an empty line.
        ("", None),
        // It keeps neither the order of an object's keys nor its spaces,
        // nor which of two ways a character was written.
        (
            r#"{"message":"its own message","level":"info"}"#,
            Some(r#"{"level":"info","message":"its own message"}"#),
        ),
        (
            r#"{"level":"info","time":"2026-12-22T17:35:19.123Z","msg":"its own time, to the millisecond"}"#,
            Some(
                r#"{"level":"info","msg":"its own time, to the millisecond","time":"2026-12-22T17:35:19.123Z"}"#,
            ),
        ),
        (
            r#"{"time":12,"level":30,"msg":"pino"}"#,
            Some(r#"{"level":30,"msg":"pino","time":12}"#),
        ),
        (
            r#"{"z": {"b": [1, 2.50, 1e400], "a": null}, "a": "<b> & \"q\" \u00e9 \\u003c"}"#,
            Some(r#"{"a":"<b> & \"q\" é \\u003c","z":{"a":null,"b":[1,2.50,1e400]}}"#),
        ),
        // An object with a message alone has the record of a plain line.
        (r#"{"message":"only a message"}"#, Some("only a message")),
        // It drops keys in its own namespace, makes text of labels, and
        // puts its own in place of labels that are not an object.
        (
            r#"{"labels":{"app":"notes","n":1,"ate.atespace":"other"},"ate.actor.uid":"mine","a":1}"#,
            Some(r#"{"a":1,"labels":{"app":"notes","n":"1"}}"#),
        ),
        (r#"{"labels":["not","a","map"],"a":1}"#, Some(r#"{"a":1}"#)),
    ];
    let mut met = 0;
    let want: Vec<&str> = include_str!("fixtures/task-lines.txt")
        .split('\n')
        .filter_map(
            |line| match changed.iter().find(|(printed, _)| *printed == line) {
                Some((_, read)) => {
                    met += 1;
                    *read
                }
                None => Some(line),
            },
        )
        .collect();
    assert_eq!(met, changed.len());
    assert_eq!(read, want);
}
