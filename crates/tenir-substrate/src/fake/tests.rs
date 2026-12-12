// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The stand-in's own behaviours, each named for where it comes from: a cluster
//! check (`c4_…`, from `docs/aegis/work/2026-12-05-agent-services/20-cluster-checks.md`
//! and its traces), the proto (`proto_…`), or the stand-in's own choice
//! (`assumed_…`). The table at the top of `fake.rs` says which is which.

use std::time::Duration;

use super::*;
use crate::control::{Config, Control, Durability, Error, Limits, Retry};

const A: &str = "growth";
const KEEP: &[u8] = b"saved";

fn digest() -> String {
    format!("registry.test/agents/notes@sha256:{}", "cd".repeat(32))
}

/// A template with one kept directory, and the limits given.
fn template(name: &str, kept: bool, cpu: i64, memory: i64) -> ate::ActorTemplate {
    let mut volumes = Vec::new();
    let mut volume_mounts = Vec::new();
    if kept {
        volumes.push(ate::Volume {
            name: "keep".into(),
            durable_dir: Some(ate::DurableDirVolumeSource {}),
            ..ate::Volume::default()
        });
        volume_mounts.push(ate::VolumeMount {
            name: "keep".into(),
            mount_path: "/data".into(),
        });
    }
    ate::ActorTemplate {
        metadata: metadata(A, name),
        containers: vec![ate::Container {
            name: "agent".into(),
            image: digest(),
            volume_mounts,
            ..ate::Container::default()
        }],
        volumes,
        snapshot_config: Some(ate::SnapshotConfig {
            preferred_fidelity: ate::SnapshotFidelity::Volumes as i32,
            ..ate::SnapshotConfig::default()
        }),
        resources: Some(ate::ResourceRequirements {
            limits: Some(ate::Resources {
                cpu_millicores: cpu,
                memory_bytes: memory,
            }),
        }),
        ..ate::ActorTemplate::default()
    }
}

struct Rig {
    fake: Fake,
    control: Control,
    _serving: Serving,
}

/// A stand-in with one active worker `w1`, one template `t` (400m, 200 MiB,
/// a kept directory) and the client that calls it once per call.
async fn rig() -> Rig {
    rig_retrying(1).await
}

/// The same, with a client that makes up to `attempts` calls where one is
/// retryable (`UNAVAILABLE`, `ABORTED`).
async fn rig_retrying(attempts: u32) -> Rig {
    let fake = Fake::new();
    let serving = fake.serve().await;
    let config = Config {
        uri: serving.uri.clone(),
        tls: None,
        token_file: None,
        limits: Limits {
            connect: Duration::from_secs(5),
            call: Duration::from_secs(5),
            resume: Duration::from_secs(5),
            suspend: Duration::from_secs(5),
        },
        retry: Retry {
            attempts,
            first: Duration::from_millis(1),
            longest: Duration::from_millis(1),
        },
    };
    let control = Control::connect(&config).await.unwrap();
    control
        .create_template(&template("t", true, 400, 200 << 20))
        .await
        .unwrap();
    fake.add_worker_sized("w1", ate::WorkerState::Active, 1000, 960 << 20, 1000);
    Rig {
        fake,
        control,
        _serving: serving,
    }
}

impl Rig {
    async fn actor(&self, name: &str) {
        self.control.create_actor(A, name, "t").await.unwrap();
    }

    /// The router resumes the actor, and the agent writes a file.
    async fn running(&self, name: &str, file: &str, content: &[u8]) {
        assert_eq!(self.fake.request(A, name).status, 200);
        self.fake.write_file(A, name, file, content);
    }

    async fn state(&self, name: &str) -> ate::ActorState {
        self.control.get_actor(A, name).await.unwrap().state()
    }

    async fn suspend(&self, name: &str, how: Durability) -> ate::Actor {
        self.control.suspend_actor(A, name, how).await.unwrap()
    }
}

fn snapshot_states(actor: &ate::Actor) -> Vec<(i32, i32)> {
    actor
        .status
        .as_ref()
        .unwrap()
        .snapshots
        .iter()
        .map(|x| (x.generation, x.durable_snapshot.as_ref().unwrap().state))
        .collect()
}

const COMPLETED: i32 = ate::SnapshotStorageState::Completed as i32;
const PENDING: i32 = ate::SnapshotStorageState::Pending as i32;

// C4: the process exits.

#[tokio::test]
async fn c4_a_process_that_exits_leaves_the_actor_running_and_a_request_gets_503() {
    let r = rig().await;
    r.actor("a1").await;
    r.running("a1", "saved", KEEP).await;
    r.suspend("a1", Durability::Synchronous).await;
    r.running("a1", "unsaved", b"later").await;

    r.fake.kill_process(A, "a1");
    r.fake.advance(Duration::from_secs(90));

    assert_eq!(r.state("a1").await, ate::ActorState::Running);
    let answer = r.fake.request(A, "a1");
    assert_eq!(answer.status, 503);
    assert_eq!(
        answer.message,
        "upstream connect error or disconnect/reset before headers. reset reason: connection termination"
    );
}

#[tokio::test]
async fn c4_a_revert_recovers_a_dead_process_to_the_last_durable_files() {
    let r = rig().await;
    r.actor("a1").await;
    r.running("a1", "saved", KEEP).await;
    r.suspend("a1", Durability::Synchronous).await;
    r.running("a1", "unsaved", b"later").await;
    r.fake.kill_process(A, "a1");

    let reverted = r.control.revert_actor(A, "a1").await.unwrap();
    assert_eq!(reverted.state(), ate::ActorState::Suspended);
    // A request now resumes it, with `saved` and without `unsaved`.
    assert_eq!(r.fake.request(A, "a1").status, 200);
    let files = r.fake.files(A, "a1");
    assert_eq!(files.get("saved").map(Vec::as_slice), Some(KEEP));
    assert!(!files.contains_key("unsaved"));
}

// C4: memory kill and killed sandbox.

#[tokio::test]
async fn c4_a_memory_kill_is_seen_crashed_2_9_s_after_with_its_message_and_time() {
    let r = rig().await;
    r.actor("m1").await;
    r.running("m1", "saved", KEEP).await;
    r.fake.advance(Duration::from_secs(30));

    r.fake.crash_out_of_memory(A, "m1");

    let actor = r.control.get_actor(A, "m1").await.unwrap();
    assert_eq!(actor.state(), ate::ActorState::Crashed);
    assert_eq!(
        actor.crash_message(),
        Some("killed for exceeding its memory limit")
    );
    let crash = actor.status.unwrap().crash.unwrap();
    assert_eq!(crash.crash_time, stamp(r.fake.now()));
    let answer = r.fake.request(A, "m1");
    assert_eq!(answer.status, 503);
    // The router's text, as run 13 `checks-b/c04.log` line 124 has it: a
    // colon after `got`, none after `want`.
    assert_eq!(
        answer.message,
        "actor growth/m1 unavailable: AssignWorker prerequisite not met for Actor: growth/m1 (got: ACTOR_STATE_CRASHED, want ACTOR_STATE_SUSPENDED)"
    );
    let reverted = r.control.revert_actor(A, "m1").await.unwrap();
    assert_eq!(reverted.state(), ate::ActorState::Suspended);
    assert_eq!(reverted.crash_message(), None);
}

/// C4 read a memory kill 2.9 s after it, polling every 2 to 3 s: with
/// [`Fake::report_crashes_after`] the actor reads `RUNNING` until the
/// stand-in's clock has moved on by the time set (S28).
#[tokio::test]
async fn c4_a_crash_reported_late_reads_running_until_it_is_reported() {
    let r = rig().await;
    r.actor("m1").await;
    r.running("m1", "saved", KEEP).await;
    r.fake.report_crashes_after(Duration::from_millis(2900));
    r.fake.crash_out_of_memory(A, "m1");
    let actor = r.control.get_actor(A, "m1").await.unwrap();
    assert_eq!(actor.state(), ate::ActorState::Running);
    r.fake.advance(Duration::from_secs(2));
    let actor = r.control.get_actor(A, "m1").await.unwrap();
    assert_eq!(actor.state(), ate::ActorState::Running);
    r.fake.advance(Duration::from_secs(1));
    let actor = r.control.get_actor(A, "m1").await.unwrap();
    assert_eq!(actor.state(), ate::ActorState::Crashed);
    assert_eq!(
        actor.crash_message(),
        Some("killed for exceeding its memory limit")
    );
}

#[tokio::test]
async fn c4_a_killed_sandbox_is_crashed_at_once_and_a_revert_loses_unsaved_files() {
    let r = rig().await;
    r.actor("k1").await;
    r.running("k1", "saved", KEEP).await;
    r.suspend("k1", Durability::Synchronous).await;
    r.running("k1", "unsaved", b"later").await;

    r.fake.kill_sandbox(A, "k1");

    let actor = r.control.get_actor(A, "k1").await.unwrap();
    assert_eq!(actor.state(), ate::ActorState::Crashed);
    assert_eq!(actor.crash_message(), Some("gVisor sandbox exited"));
    assert!(actor.status.unwrap().worker_assignment.is_none());
    r.control.revert_actor(A, "k1").await.unwrap();
    assert_eq!(r.fake.request(A, "k1").status, 200);
    let files = r.fake.files(A, "k1");
    assert!(files.contains_key("saved") && !files.contains_key("unsaved"));
}

// Reverts of a suspended actor: the proto's comment on `RevertActor`. C4 saw
// reverts of running and crashed actors only.

#[tokio::test]
async fn proto_a_revert_of_a_suspended_actor_with_nothing_local_is_refused() {
    let r = rig().await;
    r.actor("s1").await;
    // Never run: no snapshot at all.
    let refused = r.control.revert_actor(A, "s1").await.unwrap_err();
    assert!(matches!(refused, Error::FailedPrecondition(_)), "{refused}");

    // A suspend leaves a node-local snapshot: one revert works, and a retry
    // of it (the server had already succeeded) is refused.
    r.running("s1", "saved", KEEP).await;
    r.suspend("s1", Durability::Synchronous).await;
    let reverted = r.control.revert_actor(A, "s1").await.unwrap();
    assert_eq!(reverted.state(), ate::ActorState::Suspended);
    let again = r.control.revert_actor(A, "s1").await.unwrap_err();
    assert!(matches!(again, Error::FailedPrecondition(_)), "{again}");
    // The durable snapshot is kept: the actor still resumes with its file.
    assert_eq!(r.fake.request(A, "s1").status, 200);
    assert!(r.fake.files(A, "s1").contains_key("saved"));
}

#[tokio::test]
async fn proto_a_revert_after_an_asynchronous_suspend_goes_back_to_the_durable_snapshot() {
    let r = rig().await;
    r.actor("s1").await;
    r.running("s1", "v", b"1").await;
    r.suspend("s1", Durability::Synchronous).await;
    r.running("s1", "v", b"2").await;
    r.suspend("s1", Durability::Asynchronous).await;
    assert!(r.fake.upload_pending(A, "s1"));

    let reverted = r.control.revert_actor(A, "s1").await.unwrap();

    assert_eq!(snapshot_states(&reverted), [(1, COMPLETED)]);
    assert!(!r.fake.upload_pending(A, "s1"));
    assert_eq!(r.fake.request(A, "s1").status, 200);
    assert_eq!(
        r.fake.files(A, "s1").get("v").map(Vec::as_slice),
        Some(&b"1"[..])
    );
}

// C5: a synchronous suspend returns when the snapshot is durable (run 13
// `checks-a/c05.log` lines 21 to 52: after generation 2, only generation 2 is
// listed, `COMPLETED`); an asynchronous one before (lines 69 to 127:
// generation 2 `COMPLETED` and generation 3 `PENDING`).

#[tokio::test]
async fn c5_a_synchronous_suspend_is_durable_and_an_asynchronous_one_is_pending_until_it_ends() {
    let r = rig().await;
    r.actor("a1").await;
    r.running("a1", "f", b"1").await;
    let sync = r.suspend("a1", Durability::Synchronous).await;
    assert_eq!(snapshot_states(&sync), [(1, COMPLETED)]);

    r.running("a1", "f", b"2").await;
    let asynchronous = r.suspend("a1", Durability::Asynchronous).await;
    assert_eq!(
        snapshot_states(&asynchronous),
        [(1, COMPLETED), (2, PENDING)]
    );
    // A synchronous suspend replaced the older snapshot; an asynchronous one
    // did not.
    assert_eq!(
        asynchronous
            .status
            .as_ref()
            .unwrap()
            .last_assigned_generation,
        2
    );

    assert!(r.fake.finish_upload(A, "a1"));
    // Run 13 `checks-a/c05.log` line 128: once the upload has ended, the
    // older durable snapshot (generation 2 there) is still listed, in this
    // order, both `COMPLETED`.
    let done = r.control.get_actor(A, "a1").await.unwrap();
    assert_eq!(snapshot_states(&done), [(1, COMPLETED), (2, COMPLETED)]);
    assert!(!r.fake.finish_upload(A, "a1"), "nothing is pending now");
}

#[tokio::test]
async fn c5_the_snapshots_are_what_the_proto_exposes() {
    let r = rig().await;
    r.actor("a1").await;
    r.running("a1", "f", b"1").await;
    let suspended = r.suspend("a1", Durability::Synchronous).await;
    let status = suspended.status.as_ref().unwrap();
    let snapshot = &status.snapshots[0];
    assert_eq!(snapshot.owner, ate::SnapshotOwner::Actor as i32);
    assert_eq!(snapshot.fidelity, ate::SnapshotFidelity::Volumes as i32);
    assert_eq!(snapshot.locality, "node-1");
    let uri = &snapshot
        .durable_snapshot
        .as_ref()
        .unwrap()
        .object
        .as_ref()
        .unwrap()
        .snapshot_uri;
    assert!(uri.contains("/atespaces/growth/actors/") && uri.ends_with(&snapshot.uuid));
    assert_eq!(status.assigned_node, "node-1");
    assert!(status.worker_assignment.is_none());
    // The generation never goes down, even across a revert.
    r.running("a1", "f", b"2").await;
    r.fake.kill_sandbox(A, "a1");
    let reverted = r.control.revert_actor(A, "a1").await.unwrap();
    assert_eq!(reverted.status.unwrap().last_assigned_generation, 1);
    r.running("a1", "f", b"3").await;
    let again = r.suspend("a1", Durability::Synchronous).await;
    assert_eq!(snapshot_states(&again), [(2, COMPLETED)]);
}

#[tokio::test]
async fn assumed_a_failed_upload_leaves_the_previous_durable_snapshot() {
    // The proto has no failed state: dropping the pending snapshot is assumed.
    let r = rig().await;
    r.actor("a1").await;
    r.running("a1", "f", b"1").await;
    r.suspend("a1", Durability::Synchronous).await;
    r.running("a1", "f", b"2").await;
    r.suspend("a1", Durability::Asynchronous).await;
    // While pending, a resume uses the node-local snapshot.
    assert_eq!(
        r.fake.files(A, "a1").get("f").map(Vec::as_slice),
        Some(&b"2"[..])
    );

    assert!(r.fake.fail_upload(A, "a1"));

    assert_eq!(
        r.fake.files(A, "a1").get("f").map(Vec::as_slice),
        Some(&b"1"[..])
    );
    let actor = r.control.get_actor(A, "a1").await.unwrap();
    assert_eq!(snapshot_states(&actor), [(1, COMPLETED)]);
}

#[tokio::test]
async fn assumed_the_stand_ins_last_save_is_the_durable_snapshots_capture_time() {
    let r = rig().await;
    r.actor("a1").await;
    assert_eq!(r.fake.last_save(A, "a1"), None);
    r.running("a1", "f", b"1").await;
    r.fake.advance(Duration::from_secs(600));
    r.suspend("a1", Durability::Synchronous).await;
    let saved = r.fake.now();
    assert_eq!(r.fake.last_save(A, "a1"), Some(saved));

    r.fake.advance(Duration::from_secs(60));
    r.running("a1", "f", b"2").await;
    r.suspend("a1", Durability::Asynchronous).await;
    // Pending: not yet a save.
    assert_eq!(r.fake.last_save(A, "a1"), Some(saved));
    r.fake.finish_upload(A, "a1");
    assert_eq!(
        r.fake.last_save(A, "a1"),
        Some(saved + Duration::from_secs(60))
    );
}

// C1: a suspend with no durable directory.

#[tokio::test]
async fn c1_a_suspend_with_no_durable_directory_crashes_the_actor() {
    let r = rig().await;
    r.control
        .create_template(&template("bare", false, 400, 200 << 20))
        .await
        .unwrap();
    r.control.create_actor(A, "b1", "bare").await.unwrap();
    assert_eq!(r.fake.request(A, "b1").status, 200);
    let error = r
        .control
        .suspend_actor(A, "b1", Durability::Synchronous)
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Other { .. }), "{error}");
    let actor = r.control.get_actor(A, "b1").await.unwrap();
    assert_eq!(actor.state(), ate::ActorState::Crashed);
}

// C10: a worker's limits bound placement.

#[tokio::test]
async fn c10_two_fit_the_third_gets_no_room_and_a_suspend_makes_room() {
    let r = rig().await;
    for n in ["a1", "a2", "a3"] {
        r.actor(n).await;
    }
    assert_eq!(r.fake.request(A, "a1").status, 200);
    assert_eq!(r.fake.request(A, "a2").status, 200);
    let worker = r.fake.worker("w1").unwrap().status.unwrap();
    let allocated = worker.allocated.unwrap();
    assert_eq!((allocated.cpu_millicores, allocated.actors), (800, 2));
    assert_eq!(allocated.memory_bytes, 400 << 20);

    let full = r.fake.request(A, "a3");
    assert_eq!(full.status, 503);
    assert_eq!(
        full.message,
        "actor growth/a3 unavailable: no worker has room for the actor"
    );
    assert_eq!(r.state("a3").await, ate::ActorState::Suspended);
    // ASSUMED: the call's code. The router's 503 was seen (run 13
    // `checks-b/c10.log` line 29); `ResumeActor` without room was not.
    let refused = r.control.resume_actor(A, "a3").await.unwrap_err();
    assert!(matches!(refused, Error::Unavailable(_)), "{refused}");

    r.suspend("a1", Durability::Synchronous).await;
    let served = r.fake.request(A, "a3");
    assert_eq!((served.status, served.worker.as_deref()), (200, Some("w1")));
}

// From the proto (`WorkerResources.actors`): C10 filled the CPU and the memory,
// not the count.
#[tokio::test]
async fn proto_the_workers_actor_count_bounds_placement_too() {
    let r = rig().await;
    r.fake
        .add_worker_sized("w2", ate::WorkerState::Active, 100_000, 100 << 30, 1);
    r.fake.remove_worker("w1");
    r.actor("a1").await;
    r.actor("a2").await;
    assert_eq!(r.fake.request(A, "a1").status, 200);
    assert_eq!(r.fake.request(A, "a2").status, 503);
}

// C6, C6b: a draining worker.

#[tokio::test]
async fn c6b_a_drained_worker_shows_draining_at_once_before_any_sigterm() {
    let r = rig().await;
    r.actor("a1").await;
    assert_eq!(r.fake.request(A, "a1").worker.as_deref(), Some("w1"));

    r.fake.drain_worker("w1");

    let workers = r.control.list_workers().await.unwrap();
    let states: Vec<_> = workers
        .iter()
        .map(|w| (worker_name(w), worker_state(w)))
        .collect();
    assert_eq!(states, [("w1", ate::WorkerState::Draining)]);
}

// PROTO (`WorkerState`: a draining worker is "Not schedulable"). No trace shows
// placement skipping it: in C6 and C6b the request that resumed elsewhere came
// after the old pod was gone.
#[tokio::test]
async fn proto_a_drained_worker_takes_no_new_actor() {
    let r = rig().await;
    r.fake
        .add_worker_sized("w2", ate::WorkerState::Active, 1000, 960 << 20, 1000);
    r.fake.drain_worker("w1");
    r.actor("a2").await;
    assert_eq!(r.fake.request(A, "a2").worker.as_deref(), Some("w2"));
}

// ASSUMED: no trace has a request to a running actor on a draining worker,
// nor says what `drain_worker` does to its actors. The stand-in leaves them
// alone and answers 200. A test must not depend on it.
#[tokio::test]
async fn assumed_a_running_actor_on_a_drained_worker_is_left_alone_and_answered_200() {
    let r = rig().await;
    r.actor("a1").await;
    assert_eq!(r.fake.request(A, "a1").worker.as_deref(), Some("w1"));

    r.fake.drain_worker("w1");

    assert_eq!(r.state("a1").await, ate::ActorState::Running);
    assert_eq!(r.fake.request(A, "a1").status, 200);
}

// After SIGTERM: run 13 `checks-c/c06.log` lines 28 to 34 (the `SUSPENDING`
// reads at 28 to 30) and run 17 `checks-c/c06b.log` lines 43 to 57 (the run
// without the hook: the failed suspend, the old pod gone +11.7 s). The driver's synchronous suspend fails
// `UNAVAILABLE`; the actor is `SUSPENDING` and a request gets the router's
// text with `got: ACTOR_STATE_SUSPENDING`; `CRASHED` is seen only after the old
// pod is gone, six seconds and more later (`c06.log` line 46: 6 s; `c06b.log`
// line 54: 11.7 s).
#[tokio::test]
async fn c6_after_sigterm_a_plain_images_synchronous_suspend_fails_and_the_actor_is_suspending_until_its_pod_is_gone()
 {
    let r = rig().await;
    r.fake
        .add_worker_sized("w2", ate::WorkerState::Active, 1000, 960 << 20, 1000);
    r.actor("a1").await;
    r.running("a1", "saved", KEEP).await;
    r.suspend("a1", Durability::Synchronous).await;
    r.running("a1", "unsaved", b"later").await;
    r.fake.drain_worker("w1");
    r.fake.sigterm_worker("w1");

    // Before the driver's suspend the actor still reads `RUNNING` (`c06.log`
    // line 28, the state read). What a request gets in between was not seen.
    assert_eq!(r.state("a1").await, ate::ActorState::Running);
    let error = r
        .control
        .suspend_actor(A, "a1", Durability::Synchronous)
        .await
        .unwrap_err();
    let Error::Unavailable(text) = error else {
        panic!("not unavailable: {error}");
    };
    assert!(text.contains("the worker is unavailable: connection error"));

    assert_eq!(r.state("a1").await, ate::ActorState::Suspending);
    let answer = r.fake.request(A, "a1");
    assert_eq!(answer.status, 503);
    assert_eq!(
        answer.message,
        "actor growth/a1 unavailable: AssignWorker prerequisite not met for Actor: growth/a1 (got: ACTOR_STATE_SUSPENDING, want ACTOR_STATE_SUSPENDED)"
    );
    // The connection-termination text is C4's, for a process that exited: not
    // C6's.
    assert!(!answer.message.contains("connection termination"));
    // PROTO: a revert accepts crashed or running actors, and suspended ones
    // with a node-local snapshot: not a `SUSPENDING` one. The code is
    // ASSUMED. What a suspend or a resume of it answers was not seen: refused
    // loudly.
    let refused = r.control.revert_actor(A, "a1").await.unwrap_err();
    assert!(matches!(refused, Error::FailedPrecondition(_)), "{refused}");
    for refused in [
        r.control
            .suspend_actor(A, "a1", Durability::Synchronous)
            .await
            .unwrap_err(),
        r.control.resume_actor(A, "a1").await.unwrap_err(),
    ] {
        assert!(
            matches!(
                &refused,
                Error::Other {
                    code: Code::Unimplemented,
                    ..
                }
            ),
            "{refused}"
        );
    }
    assert_eq!(r.state("a1").await, ate::ActorState::Suspending);
    assert_eq!(
        r.fake.take_refusals().len(),
        2,
        "the suspend and the resume"
    );

    // The old pod is gone: `CRASHED`, and now a revert works.
    r.fake.advance(Duration::from_secs(6));
    r.fake.remove_worker("w1");
    assert_eq!(r.state("a1").await, ate::ActorState::Crashed);
    assert_eq!(
        r.fake.request(A, "a1").message,
        "actor growth/a1 unavailable: AssignWorker prerequisite not met for Actor: growth/a1 (got: ACTOR_STATE_CRASHED, want ACTOR_STATE_SUSPENDED)"
    );
    r.control.revert_actor(A, "a1").await.unwrap();
    let answer = r.fake.request(A, "a1");
    assert_eq!((answer.status, answer.worker.as_deref()), (200, Some("w2")));
    let files = r.fake.files(A, "a1");
    assert!(files.contains_key("saved") && !files.contains_key("unsaved"));
}

// After SIGTERM the first `SuspendActor` answers `UNAVAILABLE` and leaves the
// actor `SUSPENDING`. The client does not retry `UNAVAILABLE` on a suspend
// (S17): a retry would meet `SUSPENDING`, which neither a trace nor the proto
// says what Substrate answers, and which the stand-in refuses loudly. The
// caller sees the first call's `UNAVAILABLE`, and the actor `SUSPENDING`.
#[tokio::test]
async fn c6_the_client_does_not_retry_the_failed_suspend_and_the_actor_is_suspending() {
    let r = rig_retrying(4).await;
    r.actor("a1").await;
    r.running("a1", "saved", KEEP).await;
    r.fake.drain_worker("w1");
    r.fake.sigterm_worker("w1");

    let error = r
        .control
        .suspend_actor(A, "a1", Durability::Synchronous)
        .await
        .unwrap_err();

    assert_eq!(r.fake.count("SuspendActor"), 1, "no retry");
    assert!(matches!(error, Error::Unavailable(_)), "{error}");
    assert_eq!(r.state("a1").await, ate::ActorState::Suspending);
    assert!(
        r.fake.refusals().is_empty(),
        "nothing the stand-in does not model"
    );
}

#[tokio::test]
async fn c6_a_process_that_ignores_sigterm_is_suspended_and_resumes_elsewhere_with_every_file() {
    let r = rig().await;
    r.fake
        .add_worker_sized("w2", ate::WorkerState::Active, 1000, 960 << 20, 1000);
    r.actor("a1").await;
    r.fake.ignore_sigterm(A, "a1", true);
    r.running("a1", "saved", KEEP).await;
    r.fake.write_file(A, "a1", "unsaved", b"later");
    r.fake.drain_worker("w1");
    r.fake.sigterm_worker("w1");

    let suspended = r.suspend("a1", Durability::Synchronous).await;
    assert_eq!(suspended.state(), ate::ActorState::Suspended);
    let answer = r.fake.request(A, "a1");
    assert_eq!((answer.status, answer.worker.as_deref()), (200, Some("w2")));
    let files = r.fake.files(A, "a1");
    assert!(files.contains_key("saved") && files.contains_key("unsaved"));
}

#[tokio::test]
async fn c6b_a_plain_image_suspended_before_sigterm_keeps_every_file() {
    // The preStop hook holds SIGTERM back while the driver suspends.
    let r = rig().await;
    r.fake
        .add_worker_sized("w2", ate::WorkerState::Active, 1000, 960 << 20, 1000);
    r.actor("a1").await;
    r.running("a1", "saved", KEEP).await;
    r.fake.write_file(A, "a1", "unsaved", b"later");
    r.fake.drain_worker("w1");

    let suspended = r.suspend("a1", Durability::Synchronous).await;
    assert_eq!(suspended.state(), ate::ActorState::Suspended);
    r.fake.sigterm_worker("w1");
    r.fake.remove_worker("w1");

    assert_eq!(r.state("a1").await, ate::ActorState::Suspended);
    assert_eq!(r.fake.request(A, "a1").worker.as_deref(), Some("w2"));
    let files = r.fake.files(A, "a1");
    assert!(files.contains_key("saved") && files.contains_key("unsaved"));
}

#[tokio::test]
async fn c6_a_worker_removed_without_warning_crashes_its_actors_at_once() {
    let r = rig().await;
    r.fake
        .add_worker_sized("w2", ate::WorkerState::Active, 1000, 960 << 20, 1000);
    r.actor("a1").await;
    r.running("a1", "saved", KEEP).await;
    r.suspend("a1", Durability::Synchronous).await;
    r.running("a1", "unsaved", b"later").await;
    r.fake.advance(Duration::from_secs(5));

    r.fake.remove_worker("w1");

    let actor = r.control.get_actor(A, "a1").await.unwrap();
    assert_eq!(actor.state(), ate::ActorState::Crashed);
    assert_eq!(
        actor.crash_message(),
        Some("worker pod went away while hosting the actor")
    );
    assert_eq!(r.control.list_workers().await.unwrap().len(), 1);
    r.control.revert_actor(A, "a1").await.unwrap();
    let answer = r.fake.request(A, "a1");
    assert_eq!((answer.status, answer.worker.as_deref()), (200, Some("w2")));
    let files = r.fake.files(A, "a1");
    assert!(files.contains_key("saved") && !files.contains_key("unsaved"));
}

// A resume through `ResumeActor`. C6 resumed through the router; C9 saw the
// call itself answer ok (run 13 `checks-a/c09.log` lines 15 to 19), and the
// proto says what it returns.

#[tokio::test]
async fn c9_and_proto_a_resume_call_restores_the_files_of_the_latest_snapshot_and_assigns_a_worker()
{
    let r = rig().await;
    r.actor("a1").await;
    let resumed = r.control.resume_actor(A, "a1").await.unwrap();
    assert!(resumed.resumed);
    let assignment = resumed.actor.status.unwrap().worker_assignment.unwrap();
    assert_eq!(assignment.worker_pod, "w1");
    assert_eq!(assignment.node_name, "node-1");
    assert_eq!(assignment.worker_pod_ips, ["10.0.0.1"]);
    r.fake.write_file(A, "a1", "f", b"x");
    let suspended = r.suspend("a1", Durability::Synchronous).await;
    assert!(suspended.status.unwrap().worker_assignment.is_none());
    r.fake.request(A, "a1");
    assert_eq!(
        r.fake.files(A, "a1").get("f").map(Vec::as_slice),
        Some(&b"x"[..])
    );
}

// The clock: the stand-in's own choice, so that tests can compare times.

#[tokio::test]
async fn assumed_the_times_come_from_the_clock_the_test_sets() {
    let r = rig().await;
    let start = r.fake.now();
    assert_eq!(start, SystemTime::UNIX_EPOCH + Duration::from_secs(START));
    r.actor("a1").await;
    r.fake.advance(Duration::from_secs(600));
    r.fake.request(A, "a1");

    let actor = r.control.get_actor(A, "a1").await.unwrap();
    let meta = actor.metadata.unwrap();
    assert_eq!(meta.create_time, stamp(start));
    assert_eq!(meta.update_time, stamp(start + Duration::from_secs(600)));

    r.fake.set_time(start + Duration::from_secs(3600));
    r.fake.kill_sandbox(A, "a1");
    let crashed = r.control.get_actor(A, "a1").await.unwrap();
    assert_eq!(
        crashed.status.unwrap().crash.unwrap().crash_time,
        stamp(start + Duration::from_secs(3600))
    );
}

// The node-local copy: the proto (`Snapshot.locality`). Run 13
// `checks-a/c05.log` line 32 shows what was seen: a `SUSPENDED` actor's
// `COMPLETED` snapshot carries a `locality`. A detach was never run.

#[tokio::test]
async fn proto_a_later_checkpoint_clears_the_older_snapshots_node_local_copy() {
    let r = rig().await;
    r.actor("a1").await;
    r.running("a1", "f", b"1").await;
    let first = r.suspend("a1", Durability::Synchronous).await;
    assert_eq!(first.status.unwrap().snapshots[0].locality, "node-1");

    r.running("a1", "f", b"2").await;
    let second = r.suspend("a1", Durability::Asynchronous).await;
    let localities: Vec<_> = second
        .status
        .unwrap()
        .snapshots
        .iter()
        .map(|x| x.locality.clone())
        .collect();
    assert_eq!(localities, ["", "node-1"]);
}

#[tokio::test]
async fn proto_after_a_detach_a_suspended_actor_is_at_its_durable_snapshot_and_a_revert_is_refused()
{
    let r = rig().await;
    r.actor("a1").await;
    r.running("a1", "saved", KEEP).await;
    r.suspend("a1", Durability::Synchronous).await;

    r.fake.detach(A, "a1");

    let actor = r.control.get_actor(A, "a1").await.unwrap();
    assert!(
        actor
            .status
            .as_ref()
            .unwrap()
            .snapshots
            .iter()
            .all(|x| x.locality.is_empty())
    );
    let refused = r.control.revert_actor(A, "a1").await.unwrap_err();
    assert!(matches!(refused, Error::FailedPrecondition(_)), "{refused}");
    // It still resumes with its file, from the durable snapshot.
    assert_eq!(r.fake.request(A, "a1").status, 200);
    assert!(r.fake.files(A, "a1").contains_key("saved"));
}

// Placement. C10 saw that a worker's limits bound it; C11 saw which worker an
// actor got when several had room, and it was not first-fit (run 13
// `checks-a/c11.log` lines 29 to 33). The stand-in's default is deterministic,
// and a test that cares chooses.

#[tokio::test]
async fn assumed_a_test_chooses_the_worker_an_actor_lands_on() {
    let r = rig().await;
    r.fake
        .add_worker_sized("w2", ate::WorkerState::Active, 1000, 960 << 20, 1000);
    for n in ["a1", "a2"] {
        r.actor(n).await;
    }
    r.fake.place_on(A, "a1", "w2");
    r.fake.place_on(A, "a2", "w1");

    assert_eq!(r.fake.request(A, "a1").worker.as_deref(), Some("w2"));
    assert_eq!(r.fake.request(A, "a2").worker.as_deref(), Some("w1"));

    // A chosen worker with no room leaves the actor suspended, and the choice
    // is used up.
    r.actor("a3").await;
    r.fake.place_on(A, "a3", "nowhere");
    assert_eq!(r.fake.request(A, "a3").status, 503);
    assert_eq!(r.state("a3").await, ate::ActorState::Suspended);
    assert_eq!(r.fake.request(A, "a3").status, 200);
}

// A failed resume: C1's control image (run 13 `checks-a/c01.log` lines 253 to
// 264) never answered its wakeup probe, and the actor ended `CRASHED`. The
// design's lifecycle has a row for it.

#[tokio::test]
async fn c1_a_resume_that_fails_leaves_the_actor_crashed_and_c4s_revert_recovers_it() {
    let r = rig().await;
    r.actor("a1").await;
    r.running("a1", "saved", KEEP).await;
    r.suspend("a1", Durability::Synchronous).await;
    r.fake.fail_next_resume(A, "a1");

    let answer = r.fake.request(A, "a1");

    assert_eq!(answer.status, 503);
    assert_eq!(r.state("a1").await, ate::ActorState::Crashed);
    assert_eq!(r.fake.worker("w1").unwrap().status.unwrap().allocated, None);
    r.control.revert_actor(A, "a1").await.unwrap();
    assert_eq!(r.fake.request(A, "a1").status, 200);
    assert!(r.fake.files(A, "a1").contains_key("saved"));
}

// What a worker looks like: run 13 `checks-b/c10-workers-empty.json` (no
// `allocated` on an empty worker) and `c04-e1-after.yaml` lines 50 to 57 (the
// worker's name is its pod's UID, not the pod's name).

#[tokio::test]
async fn c10_an_empty_worker_has_no_allocated_its_name_is_its_pods_uid_and_its_own_uid_differs() {
    let r = rig().await;
    let empty = r.control.list_workers().await.unwrap().remove(0);
    assert_eq!(empty.status.as_ref().unwrap().allocated, None);
    assert_ne!(empty.metadata.as_ref().unwrap().name, empty.worker_pod);
    assert_eq!(empty.metadata.as_ref().unwrap().name, empty.worker_pod_uid);
    // Its own uid is a third value (`c10-workers-empty.json`, all three
    // workers): a driver that mixed it with the name or the pod's name would
    // fail on a cluster.
    let own = &empty.metadata.as_ref().unwrap().uid;
    assert!(!own.is_empty());
    for other in [
        &empty.metadata.as_ref().unwrap().name,
        &empty.worker_pod,
        &empty.worker_pod_uid,
    ] {
        assert_ne!(own, other);
    }

    r.actor("a1").await;
    let served = r.fake.request(A, "a1");
    let running = r.control.get_actor(A, "a1").await.unwrap();
    let assignment = running.status.unwrap().worker_assignment.unwrap();
    assert_eq!(assignment.worker.unwrap().name, empty.worker_pod_uid);
    assert_eq!(assignment.worker_pod, "w1");
    assert_eq!(served.worker.as_deref(), Some("w1"));
    let busy = r.control.list_workers().await.unwrap().remove(0);
    assert_eq!(busy.status.unwrap().allocated.unwrap().actors, 1);
}

// What the stand-in refuses because nothing says what happens: the record, the
// check at the end of a test, and a refusal with no side effect.

#[tokio::test]
async fn a_refusal_of_what_is_not_modelled_is_recorded_and_checked_at_the_end() {
    let r = rig().await;
    r.actor("a1").await;
    r.running("a1", "f", b"1").await;
    r.fake.kill_process(A, "a1");

    let error = r
        .control
        .suspend_actor(A, "a1", Durability::Synchronous)
        .await
        .unwrap_err();

    assert!(matches!(error, Error::Other { .. }), "{error}");
    assert_eq!(r.fake.refusals().len(), 1);
    let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        r.fake.assert_no_refusals();
    }));
    assert!(ended.is_err(), "a refusal nobody took must fail the test");
    // The test takes it, as a test whose point is the refusal does.
    assert_eq!(r.fake.take_refusals().len(), 1);
    r.fake.assert_no_refusals();
}

#[tokio::test]
async fn a_failed_resume_through_resume_actor_is_refused_before_it_changes_anything() {
    let r = rig().await;
    r.actor("a1").await;
    r.running("a1", "saved", KEEP).await;
    r.suspend("a1", Durability::Synchronous).await;
    r.fake.fail_next_resume(A, "a1");

    let error = r.control.resume_actor(A, "a1").await.unwrap_err();

    assert!(matches!(error, Error::Other { .. }), "{error}");
    assert_eq!(r.state("a1").await, ate::ActorState::Suspended);
    assert_eq!(r.fake.take_refusals().len(), 1);
    // The failure stays armed for the router.
    assert_eq!(r.fake.request(A, "a1").status, 503);
    assert_eq!(r.state("a1").await, ate::ActorState::Crashed);
}

// The stand-in's panics leave its lock free: a later call still answers.

fn panics(f: impl FnOnce() + std::panic::UnwindSafe) -> bool {
    std::panic::catch_unwind(f).is_err()
}

#[tokio::test]
async fn a_panic_of_the_stand_in_does_not_poison_its_state() {
    let r = rig().await;
    r.actor("a1").await;
    // Not running: a write, a kill.
    let f = r.fake.clone();
    assert!(panics(move || f.write_file(A, "a1", "f", b"1")));
    assert!(r.control.get_actor(A, "a1").await.is_ok());
    // Not suspended: a detach of a running actor.
    r.running("a1", "f", b"1").await;
    let f = r.fake.clone();
    assert!(panics(move || f.detach(A, "a1")));
    assert!(r.control.get_actor(A, "a1").await.is_ok());
    // A request between SIGTERM and the failed suspend (not seen).
    r.fake.drain_worker("w1");
    r.fake.sigterm_worker("w1");
    let f = r.fake.clone();
    assert!(panics(move || {
        f.request(A, "a1");
    }));
    assert!(r.control.get_actor(A, "a1").await.is_ok());
    assert_eq!(r.fake.count("GetActor"), 3);
}

// PROTO: a detach makes the latest local snapshot durable
// (`ActorSnapshotState.latest_local`, `upload_due_time`).

#[tokio::test]
async fn proto_a_detach_makes_a_pending_snapshot_durable_and_clears_its_locality() {
    let r = rig().await;
    r.actor("a1").await;
    r.running("a1", "f", b"1").await;
    r.suspend("a1", Durability::Synchronous).await;
    r.running("a1", "f", b"2").await;
    let pending = r.suspend("a1", Durability::Asynchronous).await;
    assert_eq!(snapshot_states(&pending), [(1, COMPLETED), (2, PENDING)]);

    r.fake.detach(A, "a1");

    let actor = r.control.get_actor(A, "a1").await.unwrap();
    assert_eq!(snapshot_states(&actor), [(1, COMPLETED), (2, COMPLETED)]);
    assert!(
        actor
            .status
            .as_ref()
            .unwrap()
            .snapshots
            .iter()
            .all(|x| x.locality.is_empty())
    );
    assert!(!r.fake.upload_pending(A, "a1"));
    assert_eq!(
        r.fake.files(A, "a1").get("f").map(Vec::as_slice),
        Some(&b"2"[..])
    );
}

// PROTO: `ActorStatus.snapshots` holds at most 16. Beyond that the stand-in
// refuses, loudly; what Substrate does was not seen.

#[tokio::test]
async fn proto_the_snapshot_list_holds_sixteen_and_the_next_asynchronous_suspend_is_refused() {
    let r = rig().await;
    r.actor("a1").await;
    for n in 0..MAX_SNAPSHOTS {
        r.running("a1", "f", &[u8::try_from(n).unwrap()]).await;
        r.suspend("a1", Durability::Asynchronous).await;
        assert!(r.fake.finish_upload(A, "a1"));
    }
    let actor = r.control.get_actor(A, "a1").await.unwrap();
    assert_eq!(
        actor.status.as_ref().unwrap().snapshots.len(),
        MAX_SNAPSHOTS
    );

    r.running("a1", "f", b"last").await;
    let error = r
        .control
        .suspend_actor(A, "a1", Durability::Asynchronous)
        .await
        .unwrap_err();

    assert!(matches!(error, Error::Other { .. }), "{error}");
    assert_eq!(r.state("a1").await, ate::ActorState::Running);
    assert_eq!(r.fake.take_refusals().len(), 1);
    // A synchronous suspend keeps one snapshot, so it is not refused.
    let again = r.suspend("a1", Durability::Synchronous).await;
    assert_eq!(again.status.unwrap().snapshots.len(), 1);
}

#[tokio::test]
async fn assumed_a_slow_delete_leaves_the_actor_deleting_until_its_time() {
    let r = rig().await;
    r.actor("a").await;
    r.control.create_egress_policy(A, "a", &[]).await.unwrap();
    r.fake.delete_slowly(Duration::from_secs(10));
    let uid = r.control.get_actor(A, "a").await.unwrap().uid().to_owned();
    let answered = r.control.delete_actor(A, "a", &uid).await.unwrap();
    assert_eq!(answered.state(), ate::ActorState::Deleting);
    assert_eq!(r.state("a").await, ate::ActorState::Deleting);
    assert!(r.control.get_egress_policy(A, "a").await.is_ok());
    // A repeat answers as the first did.
    let again = r.control.delete_actor(A, "a", &uid).await.unwrap();
    assert_eq!(again.state(), ate::ActorState::Deleting);
    r.fake.advance(Duration::from_secs(9));
    assert_eq!(r.state("a").await, ate::ActorState::Deleting);
    r.fake.advance(Duration::from_secs(1));
    assert!(matches!(
        r.control.get_actor(A, "a").await,
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        r.control.get_egress_policy(A, "a").await,
        Err(Error::NotFound(_))
    ));
}

#[tokio::test]
async fn assumed_a_delete_can_leave_the_egress_policy_behind() {
    let r = rig().await;
    r.actor("a").await;
    r.control.create_egress_policy(A, "a", &[]).await.unwrap();
    r.fake.delete_leaves_policy(true);
    let uid = r.control.get_actor(A, "a").await.unwrap().uid().to_owned();
    r.control.delete_actor(A, "a", &uid).await.unwrap();
    assert!(r.fake.actor(A, "a").is_none());
    let left = r.control.get_egress_policy(A, "a").await.unwrap();
    // A later session under the name meets it.
    r.actor("a").await;
    assert!(matches!(
        r.control.create_egress_policy(A, "a", &[]).await,
        Err(Error::AlreadyExists(_))
    ));
    // It goes by its own uid alone: a delete that sends none is refused,
    // and one that sends another's is too.
    assert!(matches!(
        r.control.delete_egress_policy(A, "a", "").await,
        Err(Error::FailedPrecondition(_))
    ));
    assert!(matches!(
        r.control.delete_egress_policy(A, "a", "not-its-uid").await,
        Err(Error::FailedPrecondition(_))
    ));
    let policy_uid = left.metadata.as_ref().unwrap().uid.clone();
    r.control
        .delete_egress_policy(A, "a", &policy_uid)
        .await
        .unwrap();
    assert_eq!(
        r.fake.policy_deletes(),
        ["", "not-its-uid", policy_uid.as_str()]
    );
    r.control.create_egress_policy(A, "a", &[]).await.unwrap();
}

#[tokio::test]
async fn calls_in_the_server_at_once_are_counted() {
    let r = rig().await;
    r.fake.delay("GetActor", Duration::from_millis(200));
    let reads: Vec<_> = (0..3)
        .map(|_| {
            let c = r.control.clone();
            tokio::spawn(async move { c.get_actor(A, "none").await })
        })
        .collect();
    for read in reads {
        let _ = read.await.unwrap();
    }
    assert_eq!(r.fake.most_at_once("GetActor"), 3);
    assert_eq!(r.fake.in_server("GetActor"), 0);
    assert_eq!(r.fake.most_at_once("ListActors"), 0);
}

/// Suite run 48688791646: the real API refused the keeper's read of the
/// global access policy, which named no policy, and the stand-in served it.
#[tokio::test]
async fn seen_a_policy_read_that_names_no_policy_is_refused_and_the_clients_read_names_default() {
    let r = rig().await;
    r.fake.set_global_policy(&[(
        "roles/viewer",
        &["system:serviceaccount:tenir-system:keeper"],
    )]);
    let mut raw = ate::control_client::ControlClient::connect(r._serving.uri.clone())
        .await
        .unwrap();
    let refused = raw
        .get_global_access_policy(ate::GetGlobalAccessPolicyRequest::default())
        .await
        .unwrap_err();
    assert!(
        refused.message().contains("name: Required value"),
        "{refused:?}"
    );
    let refused = raw
        .get_atespace_access_policy(ate::GetAtespaceAccessPolicyRequest {
            atespace: Some(crate::control::object("", A)),
            name: String::new(),
        })
        .await
        .unwrap_err();
    assert!(
        refused.message().contains("name: Required value"),
        "{refused:?}"
    );

    let global = r.control.get_global_access_policy().await.unwrap();
    assert_eq!(global.bindings[0].role, "roles/viewer");
}
