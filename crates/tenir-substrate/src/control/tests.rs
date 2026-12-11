// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The client against the in-process fake of the control API: every call,
//! the retries, the timeouts and the token.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use tempfile::TempDir;
use tonic::Code;

use super::*;
use crate::fake::{Fake, Serving};

const ATESPACE: &str = "growth";

fn digest() -> String {
    format!("registry.test/agents/notes@sha256:{}", "ab".repeat(32))
}

/// A template as the session driver makes them: kept directories, the trust
/// bundle, limits.
fn template(name: &str, kept: &[&str]) -> ate::ActorTemplate {
    let mut volumes: Vec<ate::Volume> = kept
        .iter()
        .enumerate()
        .map(|(i, _)| ate::Volume {
            name: format!("keep-{i}"),
            durable_dir: Some(ate::DurableDirVolumeSource {}),
            ..ate::Volume::default()
        })
        .collect();
    volumes.push(ate::Volume {
        name: "trust".into(),
        system_info: Some(ate::SystemInfoVolumeSource {
            data_sources: vec![ate::SystemInfoDataSource {
                trust_bundle: Some(ate::TrustBundleDataSource {
                    names: vec!["egress-mitm.ate.dev".into()],
                    path: "bundle.pem".into(),
                }),
                ..ate::SystemInfoDataSource::default()
            }],
        }),
        ..ate::Volume::default()
    });
    let mut volume_mounts: Vec<ate::VolumeMount> = kept
        .iter()
        .enumerate()
        .map(|(i, dir)| ate::VolumeMount {
            name: format!("keep-{i}"),
            mount_path: (*dir).into(),
        })
        .collect();
    volume_mounts.push(ate::VolumeMount {
        name: "trust".into(),
        mount_path: "/run/ate/trust".into(),
    });
    ate::ActorTemplate {
        metadata: Some(ate::ResourceMetadata {
            atespace: ATESPACE.into(),
            name: name.into(),
            ..ate::ResourceMetadata::default()
        }),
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
                cpu_millicores: 1000,
                memory_bytes: 1 << 30,
            }),
        }),
        ..ate::ActorTemplate::default()
    }
}

fn quick() -> Config {
    Config {
        uri: String::new(),
        tls: None,
        token_file: None,
        limits: Limits {
            connect: Duration::from_secs(5),
            call: Duration::from_secs(5),
            resume: Duration::from_secs(5),
            suspend: Duration::from_secs(5),
        },
        retry: Retry {
            attempts: 4,
            first: Duration::from_millis(1),
            longest: Duration::from_millis(4),
        },
    }
}

struct Rig {
    fake: Fake,
    control: Control,
    // Keeps the server and the token file alive.
    _serving: Serving,
    _dir: TempDir,
    token: PathBuf,
}

async fn rig_with(change: impl FnOnce(&mut Config)) -> Rig {
    let fake = Fake::new();
    let serving = fake.serve().await;
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("token");
    std::fs::write(&token, "token-one\n").unwrap();
    let mut config = quick();
    config.uri = serving.uri.clone();
    config.token_file = Some(token.clone());
    change(&mut config);
    let control = Control::connect(&config).await.unwrap();
    Rig {
        fake,
        control,
        _serving: serving,
        _dir: dir,
        token,
    }
}

async fn rig() -> Rig {
    rig_with(|_| {}).await
}

#[tokio::test]
async fn templates_are_created_read_listed_and_deleted() {
    let r = rig().await;
    let made = r
        .control
        .create_template(&template("notes-1", &["/data"]))
        .await
        .unwrap();
    assert_eq!(made.metadata.as_ref().unwrap().version, 1);
    assert!(!made.metadata.as_ref().unwrap().uid.is_empty());

    let got = r.control.get_template(ATESPACE, "notes-1").await.unwrap();
    assert_eq!(got.containers[0].image, digest());
    r.control
        .create_template(&template("notes-2", &["/data"]))
        .await
        .unwrap();
    let names: Vec<_> = r
        .control
        .list_templates(ATESPACE)
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.metadata.unwrap().name)
        .collect();
    assert_eq!(names, ["notes-1", "notes-2"]);

    assert!(matches!(
        r.control
            .create_template(&template("notes-1", &["/data"]))
            .await,
        Err(Error::AlreadyExists(_))
    ));
    r.control
        .delete_template(ATESPACE, "notes-2")
        .await
        .unwrap();
    assert!(matches!(
        r.control.get_template(ATESPACE, "notes-2").await,
        Err(Error::NotFound(_))
    ));
}

#[tokio::test]
async fn a_template_that_substrate_refuses_is_invalid() {
    let r = rig().await;
    let mut unpinned = template("notes-1", &["/data"]);
    unpinned.containers[0].image = "registry.test/agents/notes:latest".into();
    let error = r.control.create_template(&unpinned).await.unwrap_err();
    assert!(
        matches!(&error, Error::Invalid(m) if m.contains("pinned by digest")),
        "{error:?}"
    );
}

#[tokio::test]
async fn an_actor_goes_through_its_states() {
    let r = rig().await;
    r.fake.add_worker("w1", ate::WorkerState::Active);
    r.control
        .create_template(&template("notes-1", &["/data"]))
        .await
        .unwrap();
    let created = r
        .control
        .create_actor(ATESPACE, "notes--a1", "notes-1")
        .await
        .unwrap();
    assert_eq!(created.state(), ate::ActorState::Suspended);
    assert_eq!(created.template(), "notes-1");
    assert_eq!(created.name(), "notes--a1");
    assert_eq!(created.atespace(), ATESPACE);

    let resumed = r.control.resume_actor(ATESPACE, "notes--a1").await.unwrap();
    assert!(resumed.resumed);
    assert_eq!(resumed.actor.state(), ate::ActorState::Running);
    let again = r.control.resume_actor(ATESPACE, "notes--a1").await.unwrap();
    assert!(!again.resumed, "a running actor is not resumed again");

    let suspended = r
        .control
        .suspend_actor(ATESPACE, "notes--a1", Durability::Synchronous)
        .await
        .unwrap();
    assert_eq!(suspended.state(), ate::ActorState::Suspended);
    // Suspending a suspended actor returns it as it is.
    let same = r
        .control
        .suspend_actor(ATESPACE, "notes--a1", Durability::Asynchronous)
        .await
        .unwrap();
    assert_eq!(same.state(), ate::ActorState::Suspended);

    r.fake
        .set_state(ATESPACE, "notes--a1", ate::ActorState::Crashed);
    let crashed = r.control.get_actor(ATESPACE, "notes--a1").await.unwrap();
    assert_eq!(crashed.state(), ate::ActorState::Crashed);
    assert_eq!(crashed.crash_message(), Some("gVisor sandbox exited"));
    let reverted = r.control.revert_actor(ATESPACE, "notes--a1").await.unwrap();
    assert_eq!(reverted.state(), ate::ActorState::Suspended);
    assert_eq!(reverted.crash_message(), None);

    let listed = r.control.list_actors(ATESPACE).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert!(r.control.list_actors("another").await.unwrap().is_empty());

    let uid = reverted.uid().to_owned();
    assert!(!uid.is_empty());
    // A uid that is not the actor's removes nothing.
    assert!(
        r.control
            .delete_actor(ATESPACE, "notes--a1", "another-uid")
            .await
            .is_err()
    );
    assert!(r.control.get_actor(ATESPACE, "notes--a1").await.is_ok());
    r.control
        .delete_actor(ATESPACE, "notes--a1", &uid)
        .await
        .unwrap();
    assert!(matches!(
        r.control.get_actor(ATESPACE, "notes--a1").await,
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        r.control.create_actor(ATESPACE, "x--1", "missing").await,
        Err(Error::NotFound(_))
    ));
}

#[tokio::test]
async fn an_actor_without_a_durable_directory_cannot_be_suspended() {
    // C1: its synchronous suspend fails and the actor ends crashed.
    let r = rig().await;
    r.fake.add_worker("w1", ate::WorkerState::Active);
    r.control
        .create_template(&template("bare-1", &[]))
        .await
        .unwrap();
    r.control
        .create_actor(ATESPACE, "bare--a1", "bare-1")
        .await
        .unwrap();
    r.control.resume_actor(ATESPACE, "bare--a1").await.unwrap();
    let error = r
        .control
        .suspend_actor(ATESPACE, "bare--a1", Durability::Synchronous)
        .await
        .unwrap_err();
    assert!(
        matches!(&error, Error::Other { code: Code::Internal, message, .. } if message.contains("durable-dir")),
        "{error:?}"
    );
    let actor = r.control.get_actor(ATESPACE, "bare--a1").await.unwrap();
    assert_eq!(actor.state(), ate::ActorState::Crashed);
}

#[tokio::test]
async fn an_actor_is_pointed_at_another_template_only_when_suspended_and_alike() {
    let r = rig().await;
    r.fake.add_worker("w1", ate::WorkerState::Active);
    for name in ["notes-1", "notes-2"] {
        r.control
            .create_template(&template(name, &["/data"]))
            .await
            .unwrap();
    }
    r.control
        .create_template(&template("other-1", &["/other"]))
        .await
        .unwrap();
    r.control
        .create_template(&template("none-1", &[]))
        .await
        .unwrap();
    r.control
        .create_actor(ATESPACE, "notes--a1", "notes-1")
        .await
        .unwrap();

    let moved = r
        .control
        .point_actor_at(ATESPACE, "notes--a1", "notes-2")
        .await
        .unwrap();
    assert_eq!(moved.template(), "notes-2");
    assert_eq!(moved.metadata.unwrap().version, 2);

    // The mount of another path, and no durable directory, are refused (C8).
    for refused in ["other-1", "none-1"] {
        let error = r
            .control
            .point_actor_at(ATESPACE, "notes--a1", refused)
            .await
            .unwrap_err();
        assert!(matches!(error, Error::FailedPrecondition(_)), "{error:?}");
    }
    assert_eq!(
        r.control
            .get_actor(ATESPACE, "notes--a1")
            .await
            .unwrap()
            .template(),
        "notes-2"
    );

    // A running actor is refused, and nothing is retried: it is not a
    // conflict.
    r.control.resume_actor(ATESPACE, "notes--a1").await.unwrap();
    r.fake.forget_calls();
    let error = r
        .control
        .point_actor_at(ATESPACE, "notes--a1", "notes-1")
        .await
        .unwrap_err();
    assert!(
        matches!(&error, Error::FailedPrecondition(m) if m.contains("must be ACTOR_STATE_SUSPENDED")),
        "{error:?}"
    );
    assert_eq!(r.fake.count("UpdateActor"), 1);
}

#[tokio::test]
async fn an_egress_policy_is_created_read_replaced_and_deleted() {
    let r = rig().await;
    r.control
        .create_template(&template("notes-1", &["/data"]))
        .await
        .unwrap();
    r.control
        .create_actor(ATESPACE, "notes--a1", "notes-1")
        .await
        .unwrap();
    let rules = |host: &str| {
        vec![ate::EgressRule {
            tls_passthrough: Some(ate::TlsPassthroughRule {
                hostnames: vec![host.into()],
                ports: Some(ate::Ports {
                    numbers: vec![443],
                    ..ate::Ports::default()
                }),
            }),
            ..ate::EgressRule::default()
        }]
    };
    let made = r
        .control
        .create_egress_policy(ATESPACE, "notes--a1", &rules("api.github.com"))
        .await
        .unwrap();
    assert_eq!(made.metadata.as_ref().unwrap().name, EGRESS_POLICY);
    assert!(matches!(
        r.control
            .create_egress_policy(ATESPACE, "notes--a1", &rules("api.github.com"))
            .await,
        Err(Error::AlreadyExists(_))
    ));

    let replaced = r
        .control
        .replace_egress_policy(ATESPACE, "notes--a1", &rules("api.openai.com"))
        .await
        .unwrap();
    assert_eq!(replaced.metadata.as_ref().unwrap().version, 2);
    let got = r
        .control
        .get_egress_policy(ATESPACE, "notes--a1")
        .await
        .unwrap();
    assert_eq!(got.rules, rules("api.openai.com"));

    let policy_uid = got.metadata.as_ref().unwrap().uid.clone();
    assert!(
        r.control
            .delete_egress_policy(ATESPACE, "notes--a1", "another-uid")
            .await
            .is_err()
    );
    r.control
        .delete_egress_policy(ATESPACE, "notes--a1", &policy_uid)
        .await
        .unwrap();
    assert!(matches!(
        r.control.get_egress_policy(ATESPACE, "notes--a1").await,
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        r.control
            .replace_egress_policy(ATESPACE, "notes--a1", &rules("x.test"))
            .await,
        Err(Error::NotFound(_))
    ));
}

#[tokio::test]
async fn workers_and_access_policies_are_read() {
    let r = rig().await;
    r.fake.add_worker("w1", ate::WorkerState::Active);
    r.fake.add_worker("w2", ate::WorkerState::Draining);
    let workers = r.control.list_workers().await.unwrap();
    let states: Vec<_> = workers
        .iter()
        .map(|w| {
            (
                // The API names a worker by its pod's UID; the pod's name is
                // what the test gave.
                w.worker_pod.as_str(),
                w.status.as_ref().unwrap().state,
            )
        })
        .collect();
    assert_eq!(
        states,
        [
            ("w1", ate::WorkerState::Active as i32),
            ("w2", ate::WorkerState::Draining as i32)
        ]
    );

    assert!(matches!(
        r.control.get_atespace_access_policy(ATESPACE).await,
        Err(Error::NotFound(_))
    ));
    r.fake.set_atespace_policy(
        ATESPACE,
        &[(
            "roles/editor",
            &["system:serviceaccount:tenir-runs-growth:session-driver"],
        )],
    );
    let policy = r
        .control
        .get_atespace_access_policy(ATESPACE)
        .await
        .unwrap();
    assert_eq!(policy.bindings[0].role, "roles/editor");
    assert_eq!(
        policy.bindings[0].members,
        ["system:serviceaccount:tenir-runs-growth:session-driver"]
    );

    assert!(matches!(
        r.control.get_global_access_policy().await,
        Err(Error::NotFound(_))
    ));
    r.fake.set_global_policy(&[(
        "roles/viewer",
        &["system:serviceaccount:tenir-system:keeper"],
    )]);
    let global = r.control.get_global_access_policy().await.unwrap();
    assert_eq!(global.bindings[0].role, "roles/viewer");
}

#[tokio::test]
async fn a_list_is_read_to_its_last_page() {
    let r = rig().await;
    r.control
        .create_template(&template("notes-1", &["/data"]))
        .await
        .unwrap();
    for i in 0..5 {
        r.control
            .create_actor(ATESPACE, &format!("notes--{i}"), "notes-1")
            .await
            .unwrap();
    }
    r.fake.page_size(2);
    r.fake.forget_calls();
    let actors = r.control.list_actors(ATESPACE).await.unwrap();
    assert_eq!(actors.len(), 5);
    assert_eq!(r.fake.count("ListActors"), 3, "pages of 2, 2 and 1");
}

#[tokio::test]
async fn the_token_file_is_read_on_every_call() {
    let r = rig().await;
    let _ = r.control.get_actor(ATESPACE, "a").await;
    std::fs::write(&r.token, "  token-two  \n").unwrap();
    let _ = r.control.get_actor(ATESPACE, "a").await;
    assert_eq!(
        r.fake.tokens(),
        [Some("token-one".to_owned()), Some("token-two".to_owned())]
    );
}

#[tokio::test]
async fn a_token_that_the_api_refuses_is_not_retried() {
    let r = rig().await;
    r.fake.require_token("the-right-one");
    let error = r.control.get_actor(ATESPACE, "a").await.unwrap_err();
    assert!(matches!(error, Error::Unauthenticated(_)), "{error:?}");
    assert_eq!(r.fake.count("GetActor"), 1);

    std::fs::write(&r.token, "the-right-one").unwrap();
    let error = r.control.get_actor(ATESPACE, "a").await.unwrap_err();
    assert!(matches!(error, Error::NotFound(_)), "signed in: {error:?}");
}

#[tokio::test]
async fn a_missing_token_file_is_an_error_that_names_it() {
    let r = rig().await;
    std::fs::remove_file(&r.token).unwrap();
    let error = r.control.get_actor(ATESPACE, "a").await.unwrap_err();
    assert!(
        matches!(&error, Error::Unavailable(m) if m.contains("reading the token file") && m.contains("token")),
        "{error:?}"
    );
    assert_eq!(r.fake.count("GetActor"), 0, "nothing was sent without one");
    std::fs::write(&r.token, "  \n").unwrap();
    let error = r.control.get_actor(ATESPACE, "a").await.unwrap_err();
    assert!(
        matches!(&error, Error::Unavailable(m) if m.contains("does not hold a token")),
        "{error:?}"
    );
}

#[tokio::test]
async fn unavailable_and_aborted_are_retried_until_they_clear() {
    for (code, error) in [
        (Code::Unavailable, "unavailable"),
        (Code::Aborted, "another write landed first"),
    ] {
        let r = rig().await;
        r.fake.fail("GetActor", code, error, 2);
        let got = r.control.get_actor(ATESPACE, "a").await;
        assert!(matches!(got, Err(Error::NotFound(_))), "{code:?}: {got:?}");
        assert_eq!(
            r.fake.count("GetActor"),
            3,
            "{code:?}: two refusals, then the answer"
        );
    }
}

#[tokio::test]
async fn unavailable_is_not_retried_for_a_suspend_a_resume_or_a_revert() {
    // S17: each may have acted before its answer was lost, and a repeat meets
    // the state it left. ABORTED, which means the write did not land, is.
    for call in ["SuspendActor", "ResumeActor", "RevertActor"] {
        assert_eq!(repeat_of(call), Repeat::Once, "{call}");
        for (code, calls) in [(Code::Unavailable, 1), (Code::Aborted, 2)] {
            let r = rig().await;
            r.fake.fail(call, code, "no", 1);
            let got = match call {
                "SuspendActor" => r
                    .control
                    .suspend_actor(ATESPACE, "a", Durability::Synchronous)
                    .await
                    .map(|_| ()),
                "ResumeActor" => r.control.resume_actor(ATESPACE, "a").await.map(|_| ()),
                _ => r.control.revert_actor(ATESPACE, "a").await.map(|_| ()),
            };
            assert_eq!(r.fake.count(call), calls, "{call} {code:?}: {got:?}");
            if code == Code::Unavailable {
                assert!(matches!(got, Err(Error::Unavailable(_))), "{call}: {got:?}");
            }
        }
    }
    for call in [
        "GetActor",
        "ListActors",
        "CreateActor",
        "UpdateActor",
        "DeleteActor",
        "CreateActorTemplate",
        "UpdateActorEgressPolicy",
        "DeleteActorEgressPolicy",
    ] {
        assert_eq!(repeat_of(call), Repeat::Safe, "{call}");
    }
    let unavailable = Error::Unavailable("x".into());
    assert!(unavailable.is_retryable_for(Repeat::Safe));
    assert!(!unavailable.is_retryable_for(Repeat::Once));
    assert!(Error::Aborted("x".into()).is_retryable_for(Repeat::Once));
}

#[tokio::test]
async fn retries_stop_at_the_attempts_and_wait_between() {
    let r = rig_with(|c| {
        c.retry = Retry {
            attempts: 3,
            first: Duration::from_millis(60),
            longest: Duration::from_millis(500),
        };
    })
    .await;
    r.fake.fail("GetActor", Code::Unavailable, "down", 100);
    let started = Instant::now();
    let error = r.control.get_actor(ATESPACE, "a").await.unwrap_err();
    assert_eq!(error, Error::Unavailable("GetActor: down".into()));
    assert_eq!(r.fake.count("GetActor"), 3);
    // 60 ms and 120 ms between three attempts.
    assert!(
        started.elapsed() >= Duration::from_millis(180),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn nothing_else_is_retried() {
    for code in [
        Code::PermissionDenied,
        Code::NotFound,
        Code::FailedPrecondition,
        Code::InvalidArgument,
        Code::AlreadyExists,
        Code::Internal,
        Code::ResourceExhausted,
        Code::DeadlineExceeded,
    ] {
        let r = rig().await;
        r.fake.fail("GetActor", code, "no", 100);
        let error = r.control.get_actor(ATESPACE, "a").await.unwrap_err();
        assert!(!error.is_retryable(), "{code:?}");
        assert_eq!(r.fake.count("GetActor"), 1, "{code:?}");
    }
}

#[tokio::test]
async fn a_conflicting_write_reads_the_object_again() {
    let r = rig().await;
    for name in ["notes-1", "notes-2"] {
        r.control
            .create_template(&template(name, &["/data"]))
            .await
            .unwrap();
    }
    r.control
        .create_actor(ATESPACE, "notes--a1", "notes-1")
        .await
        .unwrap();
    r.fake.forget_calls();
    r.fake
        .fail("UpdateActor", Code::Aborted, "the actor changed", 1);
    let moved = r
        .control
        .point_actor_at(ATESPACE, "notes--a1", "notes-2")
        .await
        .unwrap();
    assert_eq!(moved.template(), "notes-2");
    assert_eq!(
        r.fake.calls(),
        ["GetActor", "UpdateActor", "GetActor", "UpdateActor"],
        "each attempt reads the uid and version that it sends"
    );
}

#[tokio::test]
async fn each_class_of_call_has_its_own_limit() {
    let r = rig_with(|c| {
        c.limits.call = Duration::from_millis(150);
        c.limits.resume = Duration::from_secs(5);
        c.limits.suspend = Duration::from_secs(5);
    })
    .await;
    r.fake.add_worker("w1", ate::WorkerState::Active);
    r.control
        .create_template(&template("notes-1", &["/data"]))
        .await
        .unwrap();
    r.control
        .create_actor(ATESPACE, "notes--a1", "notes-1")
        .await
        .unwrap();
    let slow = Duration::from_millis(500);

    // A read that takes longer than the call limit ends in a timeout, and is
    // not tried again.
    r.fake.delay("GetActor", slow);
    r.fake.forget_calls();
    let started = Instant::now();
    let error = r
        .control
        .get_actor(ATESPACE, "notes--a1")
        .await
        .unwrap_err();
    assert_eq!(
        error,
        Error::Timeout {
            call: "GetActor",
            limit: Duration::from_millis(150)
        }
    );
    assert!(started.elapsed() < slow, "it did not wait for the answer");
    assert_eq!(r.fake.count("GetActor"), 1);

    // The same wait is fine for a resume, which blocks until the wakeup
    // probe answers, and for a synchronous suspend, which waits for the
    // snapshot, but not for an asynchronous suspend, which answers at once.
    r.fake.delay("ResumeActor", slow);
    let resumed = r.control.resume_actor(ATESPACE, "notes--a1").await.unwrap();
    assert!(resumed.resumed);
    r.fake.delay("SuspendActor", slow);
    let asynchronous = r
        .control
        .suspend_actor(ATESPACE, "notes--a1", Durability::Asynchronous)
        .await
        .unwrap_err();
    assert!(matches!(
        asynchronous,
        Error::Timeout {
            call: "SuspendActor",
            ..
        }
    ));
    // The asynchronous suspend was cut off after the fake had suspended the
    // actor, so resume it for the synchronous one.
    r.fake
        .set_state(ATESPACE, "notes--a1", ate::ActorState::Running);
    let synchronous = r
        .control
        .suspend_actor(ATESPACE, "notes--a1", Durability::Synchronous)
        .await
        .unwrap();
    assert_eq!(synchronous.state(), ate::ActorState::Suspended);
}

#[test]
fn the_default_limits_allow_the_blocking_calls() {
    let limits = Limits::default();
    // A resume waits for the probe's 30 s (the template's own limit) and the
    // measured starts take 8.4 s at 250m (C1, C9).
    assert!(limits.resume > Duration::from_secs(30));
    // A synchronous suspend of 100 MB took about a second (C5).
    assert!(limits.suspend >= Duration::from_secs(60));
    assert!(
        limits.call >= Duration::from_secs(10),
        "CreateActor: 130 ms (C11)"
    );
    assert!(limits.connect <= Duration::from_secs(10));
}

#[test]
fn the_wait_between_attempts_doubles_to_a_limit() {
    let retry = Retry::default();
    let waits: Vec<u64> = (1..=7).map(|a| retry.wait(a).as_millis() as u64).collect();
    assert_eq!(waits, [200, 400, 800, 1600, 2000, 2000, 2000]);
    assert_eq!(retry.wait(0), Duration::from_millis(200));
    assert_eq!(retry.wait(100), Duration::from_secs(2));
}

#[test]
fn a_status_becomes_the_error_that_callers_act_on() {
    use tonic::Status;
    let of = |code| Error::from_status("Call", Status::new(code, "text"));
    assert_eq!(of(Code::NotFound), Error::NotFound("Call: text".into()));
    assert_eq!(
        of(Code::AlreadyExists),
        Error::AlreadyExists("Call: text".into())
    );
    assert_eq!(
        of(Code::PermissionDenied),
        Error::PermissionDenied("Call: text".into())
    );
    assert_eq!(
        of(Code::Unauthenticated),
        Error::Unauthenticated("Call: text".into())
    );
    assert_eq!(
        of(Code::FailedPrecondition),
        Error::FailedPrecondition("Call: text".into())
    );
    assert_eq!(of(Code::Aborted), Error::Aborted("Call: text".into()));
    assert_eq!(
        of(Code::InvalidArgument),
        Error::Invalid("Call: text".into())
    );
    assert_eq!(
        of(Code::Unavailable),
        Error::Unavailable("Call: text".into())
    );
    assert_eq!(
        of(Code::Internal),
        Error::Other {
            call: "Call",
            code: Code::Internal,
            message: "text".into()
        }
    );
    let retryable: Vec<bool> = [Code::Aborted, Code::Unavailable, Code::NotFound]
        .map(|c| of(c).is_retryable())
        .into();
    assert_eq!(retryable, [true, true, false]);
}

#[tokio::test]
async fn the_cluster_defaults_are_where_a_pod_mounts_them() {
    let c = Config::in_cluster("ate-system");
    assert_eq!(c.uri, "https://api.ate-system.svc:443");
    let tls = c.tls.unwrap();
    assert_eq!(tls.server_name, "api.ate-system.svc");
    assert_eq!(
        tls.ca_file,
        PathBuf::from("/run/servicedns-ca/trust-bundle.pem")
    );
    assert_eq!(c.token_file, Some("/var/run/secrets/ateapi/token".into()));
}

#[tokio::test]
async fn a_client_that_cannot_be_made_says_why() {
    let mut c = Config::in_cluster("ate-system");
    c.tls.as_mut().unwrap().ca_file = "/nonexistent/trust-bundle.pem".into();
    let Err(error) = Control::connect(&c).await else {
        panic!("no trust bundle, no client");
    };
    assert!(
        matches!(&error, Error::Setup(m) if m.contains("trust-bundle.pem") && m.contains("api.ate-system.svc")),
        "{error:?}"
    );
    let mut c = quick();
    c.uri = "not a uri".into();
    assert!(matches!(Control::connect(&c).await, Err(Error::Setup(_))));
}

#[tokio::test]
async fn an_api_that_is_not_there_ends_in_an_error_after_the_retries() {
    // A port nobody listens on.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let uri = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let mut c = quick();
    c.uri = uri;
    c.limits.connect = Duration::from_millis(300);
    c.limits.call = Duration::from_millis(500);
    let control = Control::connect(&c).await.unwrap();
    let started = Instant::now();
    let error = control.get_actor(ATESPACE, "a").await.unwrap_err();
    assert!(
        matches!(error, Error::Unavailable(_) | Error::Timeout { .. }),
        "{error:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(10));
}

/// A certificate authority and a server certificate that it signed for
/// `names`, as PEM: the authority, the certificate, its key.
fn pki(names: &[&str]) -> (String, String, String) {
    use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
    let mut authority = CertificateParams::new(Vec::<String>::new()).unwrap();
    authority.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let authority = CertifiedIssuer::self_signed(authority, KeyPair::generate().unwrap()).unwrap();
    let key = KeyPair::generate().unwrap();
    let leaf = CertificateParams::new(names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>())
        .unwrap()
        .signed_by(&key, &authority)
        .unwrap();
    (authority.as_ref().pem(), leaf.pem(), key.serialize_pem())
}

/// The API's serving certificate names Services, not the address dialled
/// (C9): the client verifies it against Substrate's trust bundle with the
/// server name it is told, and trusts nothing else.
#[tokio::test]
async fn the_api_is_verified_against_the_trust_bundle_with_the_service_name() {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let (ca, certificate, key) = pki(&["api.ate-system.svc"]);
    let (other_ca, ..) = pki(&["api.ate-system.svc"]);
    let fake = Fake::new();
    let serving = fake.serve_tls(&certificate, &key).await;
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("token");
    std::fs::write(&token, "token-one").unwrap();
    let bundle = |name: &str, pem: &str| {
        let path = dir.path().join(name);
        std::fs::write(&path, pem).unwrap();
        path
    };
    let client = |ca_file: PathBuf, server_name: &str| {
        let mut config = quick();
        config.uri = serving.uri.clone();
        config.token_file = Some(token.clone());
        config.tls = Some(Tls {
            ca_file,
            server_name: server_name.into(),
        });
        config.retry.attempts = 1;
        config
    };

    // The bundle that signed it, and the name it carries: reached, and the
    // token went over the encrypted connection.
    let control = Control::connect(&client(bundle("ca.pem", &ca), "api.ate-system.svc"))
        .await
        .unwrap();
    let error = control.get_actor(ATESPACE, "a").await.unwrap_err();
    assert!(matches!(error, Error::NotFound(_)), "{error:?}");
    assert_eq!(fake.tokens(), [Some("token-one".to_owned())]);

    // Another name than the one the certificate carries.
    let control = Control::connect(&client(bundle("ca.pem", &ca), "api.other.svc"))
        .await
        .unwrap();
    let error = control.get_actor(ATESPACE, "a").await.unwrap_err();
    assert!(matches!(error, Error::Unavailable(_)), "{error:?}");

    // Another authority's bundle.
    let control = Control::connect(&client(
        bundle("other.pem", &other_ca),
        "api.ate-system.svc",
    ))
    .await
    .unwrap();
    let error = control.get_actor(ATESPACE, "a").await.unwrap_err();
    assert!(matches!(error, Error::Unavailable(_)), "{error:?}");
    assert_eq!(
        fake.count("GetActor"),
        1,
        "nothing reached the API but the first"
    );
}

/// A TCP relay on a port of its own to one server, then another: what the
/// client dials stays the same while the server behind it changes. Each
/// switch cuts the connections relayed so far, as a server that restarts.
struct Relay {
    at: std::net::SocketAddr,
    to: Arc<std::sync::Mutex<String>>,
    open: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Relay {
    async fn to(uri: &str) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let to = Arc::new(std::sync::Mutex::new(Self::address(uri)));
        let open = Arc::new(std::sync::Mutex::new(Vec::new()));
        let task = {
            let (to, open) = (to.clone(), open.clone());
            tokio::spawn(async move {
                while let Ok((mut inbound, _)) = listener.accept().await {
                    let target = to.lock().unwrap().clone();
                    open.lock().unwrap().push(tokio::spawn(async move {
                        if let Ok(mut outbound) = tokio::net::TcpStream::connect(target).await {
                            let _ =
                                tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                        }
                    }));
                }
            })
        };
        Self { at, to, open, task }
    }

    fn address(uri: &str) -> String {
        uri.split("://").nth(1).unwrap().to_owned()
    }

    /// From now on to `uri`, and every connection relayed so far is cut.
    fn switch(&self, uri: &str) {
        *self.to.lock().unwrap() = Self::address(uri);
        for relayed in self.open.lock().unwrap().drain(..) {
            relayed.abort();
        }
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
        self.switch("http://127.0.0.1:1");
    }
}

/// S7: the trust bundle is read again for every new connection. Substrate's
/// CA rotates: the connection that works goes on serving while the file
/// changes, a half-written bundle included; the next connection, to a
/// server with a certificate of the new CA, is verified against the bundle
/// as it is then, with no new client. Before, every reconnect failed until
/// the process restarted.
#[tokio::test]
async fn the_trust_bundle_is_read_again_when_the_client_reconnects() {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let (old_ca, old_cert, old_key) = pki(&["api.ate-system.svc"]);
    let (new_ca, new_cert, new_key) = pki(&["api.ate-system.svc"]);
    let (old, new) = (Fake::new(), Fake::new());
    let old_serving = old.serve_tls(&old_cert, &old_key).await;
    let new_serving = new.serve_tls(&new_cert, &new_key).await;
    let relay = Relay::to(&old_serving.uri).await;
    let dir = tempfile::tempdir().unwrap();
    let bundle = dir.path().join("trust-bundle.pem");
    std::fs::write(&bundle, &old_ca).unwrap();
    let mut config = quick();
    config.uri = format!("https://{}", relay.at);
    config.tls = Some(Tls {
        ca_file: bundle.clone(),
        server_name: "api.ate-system.svc".into(),
    });
    let control = Control::connect(&config).await.unwrap();
    let reached = |e: Error| assert!(matches!(e, Error::NotFound(_)), "{e:?}");
    reached(control.get_actor(ATESPACE, "a").await.unwrap_err());
    assert_eq!(old.count("GetActor"), 1);

    // The file changes, half written, then to the new CA alone: the
    // connection that works goes on.
    std::fs::write(&bundle, "-----BEGIN CERTIFICATE-----\nMIIB").unwrap();
    reached(control.get_actor(ATESPACE, "a").await.unwrap_err());
    std::fs::write(&bundle, &new_ca).unwrap();
    reached(control.get_actor(ATESPACE, "a").await.unwrap_err());
    assert_eq!(old.count("GetActor"), 3);

    // The server restarts with the new CA's certificate. The call that
    // finds the old connection cut fails (the client does not repeat a
    // transport error); the next reconnects, reads the bundle again, and is
    // verified.
    relay.switch(&new_serving.uri);
    let reconnected = again(&control).await;
    reached(reconnected);
    assert_eq!(new.count("GetActor"), 1);

    // A bundle that cannot be read fails the reconnect; once it is
    // whole again, the next one succeeds, with the same client.
    std::fs::write(&bundle, "").unwrap();
    relay.switch(&new_serving.uri);
    let error = again(&control).await;
    assert!(matches!(error, Error::Unavailable(_)), "{error:?}");
    assert_eq!(new.count("GetActor"), 1);
    std::fs::write(&bundle, format!("{old_ca}{new_ca}")).unwrap();
    reached(control.get_actor(ATESPACE, "a").await.unwrap_err());
    assert_eq!(new.count("GetActor"), 2);
}

/// A read after the connection under it was cut: the first call may meet
/// the cut, and the one after it connects again.
async fn again(control: &Control) -> Error {
    match control.get_actor(ATESPACE, "a").await.unwrap_err() {
        Error::Other { message, .. } if message.contains("transport error") => {
            control.get_actor(ATESPACE, "a").await.unwrap_err()
        }
        other => other,
    }
}

/// A bundle that cannot be read when the client is made is refused then.
#[tokio::test]
async fn a_client_whose_trust_bundle_cannot_be_read_is_not_made() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = quick();
    config.uri = "https://127.0.0.1:1".into();
    for (pem, said) in [
        (None, "reading the trust bundle"),
        (Some(""), "holds no certificate"),
    ] {
        let bundle = dir.path().join("bundle.pem");
        let _ = std::fs::remove_file(&bundle);
        if let Some(pem) = pem {
            std::fs::write(&bundle, pem).unwrap();
        }
        config.tls = Some(Tls {
            ca_file: bundle,
            server_name: "api.ate-system.svc".into(),
        });
        let refused = Control::connect(&config).await.err().unwrap();
        assert!(
            matches!(&refused, Error::Setup(m) if m.contains(said)),
            "{refused:?}"
        );
    }
}

/// A guard that lets `left` checks pass and then refuses, or lapses when
/// `lapse` is told to.
struct Switch {
    left: std::sync::Mutex<u32>,
    lapse: tokio::sync::watch::Sender<bool>,
}

impl Switch {
    fn new(left: u32) -> Arc<Self> {
        Arc::new(Self {
            left: std::sync::Mutex::new(left),
            lapse: tokio::sync::watch::channel(false).0,
        })
    }
}

impl Guard for Switch {
    fn check(&self) -> Result<(), String> {
        let mut left = self.left.lock().unwrap();
        if *left == 0 || *self.lapse.borrow() {
            return Err("this replica no longer holds the lease".into());
        }
        *left -= 1;
        Ok(())
    }

    fn lapsed(&self) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        let mut lapse = self.lapse.subscribe();
        Box::pin(async move {
            let _ = lapse.wait_for(|l| *l).await;
        })
    }
}

#[tokio::test]
async fn a_guarded_write_asks_the_guard_before_each_repeat() {
    // S33 b: the client repeats a safe write on UNAVAILABLE; the guard is
    // asked again first, so a replica that lost its lease between two
    // attempts sends nothing more.
    let r = rig().await;
    r.control
        .create_template(&template("t", &["/data"]))
        .await
        .unwrap();
    r.fake.fail("CreateActor", Code::Unavailable, "down", 3);
    let guarded = r.control.guarded(Switch::new(1));
    let got = guarded.create_actor(ATESPACE, "a", "t").await;
    assert!(
        matches!(&got, Err(Error::Lapsed { call: "CreateActor", why }) if why.contains("lease")),
        "{got:?}"
    );
    assert_eq!(
        r.fake.count("CreateActor"),
        1,
        "the first attempt went, the repeat did not"
    );
    // The unguarded client repeats as before.
    let got = r.control.create_actor(ATESPACE, "a", "t").await;
    assert!(got.is_ok(), "{got:?}");
    assert_eq!(r.fake.count("CreateActor"), 4);
}

#[tokio::test]
async fn a_guarded_write_in_flight_is_given_up_when_the_guard_lapses() {
    // S2: a synchronous suspend can last minutes; a replica whose lease
    // lapses gives it up, and does not wait for the answer.
    let r = rig_with(|c| c.limits.call = Duration::from_secs(60)).await;
    r.control
        .create_template(&template("t", &["/data"]))
        .await
        .unwrap();
    r.fake.delay("CreateActor", Duration::from_secs(30));
    let switch = Switch::new(10);
    let guarded = r.control.guarded(switch.clone());
    let started = Instant::now();
    let call = tokio::spawn(async move { guarded.create_actor(ATESPACE, "a", "t").await });
    for _ in 0..500 {
        if r.fake.most_at_once("CreateActor") == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(
        r.fake.most_at_once("CreateActor"),
        1,
        "the call is in flight"
    );
    switch.lapse.send_replace(true);
    let got = call.await.unwrap();
    assert!(
        matches!(&got, Err(Error::Lapsed { call: "CreateActor", why }) if why.contains("given up")),
        "{got:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "given up at once, not after the 30 s the server takes: {:?}",
        started.elapsed()
    );
    // The stand-in drops a call whose client gave it up: nothing was made.
    // Agent Substrate may still carry out what it received (see the module).
    for _ in 0..500 {
        if r.fake.in_server("CreateActor") == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(r.fake.actor(ATESPACE, "a").is_none());
}

#[tokio::test]
async fn a_guard_never_stops_a_read() {
    let r = rig().await;
    let guarded = r.control.guarded(Switch::new(0));
    let got = guarded.get_actor(ATESPACE, "a").await;
    assert!(matches!(got, Err(Error::NotFound(_))), "{got:?}");
    assert!(guarded.list_actors(ATESPACE).await.unwrap().is_empty());
    let got = guarded.delete_actor(ATESPACE, "a", "").await;
    assert!(
        matches!(
            got,
            Err(Error::Lapsed {
                call: "DeleteActor",
                ..
            })
        ),
        "{got:?}"
    );
    assert_eq!(
        r.fake.count("DeleteActor"),
        0,
        "a refused write is not sent"
    );
}

#[test]
fn an_error_says_the_cause_of_a_transport_error() {
    let mut status = tonic::Status::new(tonic::Code::Unknown, "transport error");
    status.set_source(std::sync::Arc::new(std::io::Error::new(
        std::io::ErrorKind::ConnectionRefused,
        "tcp connect error: Connection refused",
    )));
    let error = Error::from_status("ListActors", status);
    assert_eq!(
        error.to_string(),
        "ListActors: Unknown: transport error: tcp connect error: Connection refused"
    );
    let plain = Error::from_status("GetActor", tonic::Status::not_found("actor x"));
    assert_eq!(plain.to_string(), "GetActor: actor x");
}
