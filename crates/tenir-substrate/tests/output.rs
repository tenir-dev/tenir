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
