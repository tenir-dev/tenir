// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

use std::sync::Mutex;
use std::time::Duration;

use tenir_record::Name;
use tenir_substrate::control::Control;
use tenir_substrate::fake::Fake;
use tonic::Code;

use super::*;
use crate::config::{Found, Loaded};
use crate::driver::tests::{add_events, control_config, driver_of, rig};
use crate::driver::{Made, Unusable};
use crate::leader::Timing;
use crate::leader::memory::{Memory, MemoryLease};
use crate::testing::{file, session};

/// Agents that are given, as a ConfigMap read would give them, with the
/// reads counted, and the next read made to fail when asked.
struct Fixed(Mutex<Loaded>, Mutex<(u32, bool)>);

impl Fixed {
    fn of(agents: &[&str]) -> Self {
        Self(
            Mutex::new(Loaded {
                agents: agents
                    .iter()
                    .map(|a| Found {
                        config_map: (*a).to_owned(),
                        file: file(a, &[("v1", &["/data"])], "v1", 10),
                    })
                    .collect(),
                refused: Vec::new(),
            }),
            Mutex::new((0, false)),
        )
    }

    fn reads(&self) -> u32 {
        self.1.lock().unwrap().0
    }

    fn fail_next(&self) {
        self.1.lock().unwrap().1 = true;
    }
}

impl AgentSource for Fixed {
    async fn agents(&self) -> Result<Loaded, Error> {
        let fail = {
            let mut reads = self.1.lock().unwrap();
            reads.0 += 1;
            std::mem::take(&mut reads.1)
        };
        if fail {
            return Err(Error::Invalid("the API server did not answer".into()));
        }
        Ok(self.0.lock().unwrap().clone())
    }
}

fn service(driver: Driver<MemoryLease>, source: Fixed) -> Service<Fixed, MemoryLease> {
    Service::new(Arc::new(driver), source)
}

#[tokio::test]
async fn a_replica_without_the_lease_does_nothing() {
    let r = rig().await;
    let standby = driver_of(&r.control, &r.lease, "driver-b").await;
    let service = service(standby, Fixed::of(&["notes"]));
    let tick = service.tick().await.unwrap();
    assert!(!tick.leading && tick.agents.is_empty());
    assert!(r.fake.calls().is_empty());
}

#[tokio::test]
async fn a_pass_creates_the_templates_and_the_next_one_changes_nothing() {
    let r = rig().await;
    let service = service(r.driver, Fixed::of(&["notes", "todos"]));
    let first = service.tick().await.unwrap();
    assert!(first.leading);
    let made = |t: &Tick| -> Vec<(String, Vec<Made>)> {
        t.agents
            .iter()
            .map(|a| {
                (
                    a.agent.as_str().to_owned(),
                    a.templates
                        .as_ref()
                        .unwrap()
                        .iter()
                        .map(|o| o.made.clone().unwrap())
                        .collect(),
                )
            })
            .collect()
    };
    assert_eq!(
        made(&first),
        [
            ("notes".to_owned(), vec![Made::Created]),
            ("todos".to_owned(), vec![Made::Created]),
        ]
    );
    assert_eq!(r.fake.templates("growth").len(), 2);

    let second = service.tick().await.unwrap();
    assert_eq!(
        made(&second),
        [
            ("notes".to_owned(), vec![Made::Existed]),
            ("todos".to_owned(), vec![Made::Existed]),
        ]
    );
    assert_eq!(r.fake.count("CreateActorTemplate"), 2);
}

#[tokio::test]
async fn an_agent_that_cannot_be_served_does_not_stop_the_others() {
    let r = rig().await;
    r.fake.fail(
        "CreateActorTemplate",
        Code::PermissionDenied,
        "lacks can_create_actor_template",
        1,
    );
    let service = service(r.driver, Fixed::of(&["notes", "todos"]));
    let tick = service.tick().await.unwrap();
    assert!(tick.leading);
    assert!(tick.agents[0].templates.is_err());
    assert_eq!(
        tick.agents[1].templates.as_ref().unwrap()[0].made,
        Ok(Made::Created)
    );
    // The next pass makes the one that failed.
    let again = service.tick().await.unwrap();
    assert_eq!(
        again.agents[0].templates.as_ref().unwrap()[0].made,
        Ok(Made::Created)
    );
}

#[tokio::test]
async fn a_config_map_that_could_not_be_used_is_reported_and_the_rest_served() {
    let r = rig().await;
    let source = Fixed::of(&["notes"]);
    source.0.lock().unwrap().refused.push(Refused {
        config_map: "broken".into(),
        agent: Some("broken".into()),
        reason: "it has no agent.yaml".into(),
    });
    let tick = service(r.driver, source).tick().await.unwrap();
    assert_eq!(tick.refused.len(), 1);
    assert_eq!(tick.refused[0].config_map, "broken");
    assert_eq!(tick.agents.len(), 1);
    assert!(!tick.agents[0].from_last_file);
}

/// A source whose `notes` ConfigMap holds a file the driver cannot read.
fn unreadable(source: &Fixed) {
    let mut loaded = source.0.lock().unwrap();
    loaded.agents.retain(|a| a.config_map != "notes");
    loaded.refused.push(Refused {
        config_map: "notes".into(),
        agent: Some("notes".into()),
        reason: "settings.atOnce: at least 1".into(),
    });
}

#[tokio::test]
async fn an_unreadable_file_after_a_good_one_leaves_the_agent_on_the_last_file() {
    let r = rig().await;
    let fake = r.fake.clone();
    let service = service(r.driver, Fixed::of(&["notes", "todos"]));
    let first = service.tick().await.unwrap();
    let good = service.agent(&Name::new("notes").unwrap()).unwrap();
    assert_eq!(first.agents.len(), 2);

    unreadable(&service.source);
    let tick = service.tick().await.unwrap();
    // The fault is reported, and notes is served from its last file.
    assert_eq!(tick.refused.len(), 1);
    assert_eq!(tick.refused[0].config_map, "notes");
    let notes = tick
        .agents
        .iter()
        .find(|a| a.agent.as_str() == "notes")
        .unwrap();
    assert!(notes.from_last_file);
    assert_eq!(notes.file, good);
    assert_eq!(notes.templates.as_ref().unwrap()[0].made, Ok(Made::Existed));
    assert_eq!(
        service.agent(&Name::new("notes").unwrap()),
        Some(good.clone())
    );
    // A session of it still opens.
    let c = tenir_record::agent::Caller::parse("support/nightly-triage").unwrap();
    let served = service.agent(&Name::new("notes").unwrap()).unwrap();
    service
        .driver()
        .open_session(&served, &session(&c, "a").ask())
        .await
        .unwrap();
    // It stays on the last file for as long as the fault lasts.
    let later = service.tick().await.unwrap();
    assert!(
        later
            .agents
            .iter()
            .any(|a| a.agent.as_str() == "notes" && a.from_last_file)
    );

    // A ConfigMap that is gone takes its agent with it.
    service.source.0.lock().unwrap().refused.clear();
    let gone = service.tick().await.unwrap();
    assert_eq!(
        gone.agents
            .iter()
            .map(|a| a.agent.as_str())
            .collect::<Vec<_>>(),
        ["todos"]
    );
    assert!(service.agent(&Name::new("notes").unwrap()).is_none());
    assert_eq!(fake.count("DeleteActorTemplate"), 0);
}

#[tokio::test]
async fn after_a_restart_an_unreadable_file_leaves_its_agent_unserved() {
    let r = rig().await;
    // The driver read notes before; this replica starts now, and the file
    // cannot be read.
    let source = Fixed::of(&["notes", "todos"]);
    unreadable(&source);
    let service = service(r.driver, source);
    let tick = service.tick().await.unwrap();
    assert_eq!(tick.refused.len(), 1);
    assert_eq!(
        tick.agents
            .iter()
            .map(|a| a.agent.as_str())
            .collect::<Vec<_>>(),
        ["todos"],
        "notes is not served"
    );
    assert!(service.agent(&Name::new("notes").unwrap()).is_none());
    assert!(service.agent(&Name::new("todos").unwrap()).is_some());
    assert_eq!(r.fake.templates("growth").len(), 1, "todos' alone");

    // Once a file can be read, it is served.
    let fixed = Fixed::of(&["notes"]);
    let found = fixed.0.lock().unwrap().agents.remove(0);
    {
        let mut loaded = service.source.0.lock().unwrap();
        loaded.refused.clear();
        loaded.agents.insert(0, found);
    }
    let tick = service.tick().await.unwrap();
    assert_eq!(tick.agents.len(), 2);
    assert!(service.agent(&Name::new("notes").unwrap()).is_some());
}

/// An agent the driver serves no file of is "not read yet" while a
/// ConfigMap names it or before any read, and gone only when a fresh read
/// names it nowhere.
#[tokio::test]
async fn an_agent_not_served_is_gone_only_when_a_fresh_read_names_it_nowhere() {
    let r = rig().await;
    let source = Fixed::of(&["notes", "todos"]);
    unreadable(&source);
    let service = service(r.driver, source);
    let notes = Name::new("notes").unwrap();
    let other = Name::new("other").unwrap();
    // Before any read: nothing can be told.
    assert!(matches!(
        service.missing(&other, Instant::now()).await,
        Missing::NotRead(_)
    ));
    service.tick().await.unwrap();
    // After a restart, notes' file cannot be read: not served, and not gone.
    assert!(service.agent(&notes).is_none());
    let Missing::NotRead(why) = service.missing(&notes, Instant::now()).await else {
        panic!("notes is named by a ConfigMap");
    };
    assert!(why.contains("ConfigMap names"), "{why}");
    // An agent no ConfigMap names, asked just after the pass: gone, from
    // the pass's read, with no read of its own.
    let reads = service.source.reads();
    assert_eq!(service.missing(&other, Instant::now()).await, Missing::Gone);
    assert_eq!(service.source.reads(), reads);
    // A new agent's ConfigMap after the pass: the next question, later than
    // READ_FRESH after the pass's read, reads again and finds it named.
    tokio::time::sleep(READ_FRESH + Duration::from_millis(100)).await;
    let fixed = Fixed::of(&["other"]);
    let found = fixed.0.lock().unwrap().agents.remove(0);
    service.source.0.lock().unwrap().agents.push(found);
    assert!(matches!(
        service.missing(&other, Instant::now()).await,
        Missing::NotRead(_)
    ));
    assert_eq!(service.source.reads(), reads + 1);
    // Questions that arrive at once for an agent that is gone share one
    // read.
    tokio::time::sleep(READ_FRESH + Duration::from_millis(100)).await;
    let gone = Name::new("gone").unwrap();
    let asked = Instant::now();
    let all = futures::future::join_all((0..10).map(|_| service.missing(&gone, asked))).await;
    assert!(all.iter().all(|m| *m == Missing::Gone), "{all:?}");
    assert_eq!(service.source.reads(), reads + 2);
    // A read that fails cannot tell.
    tokio::time::sleep(READ_FRESH + Duration::from_millis(100)).await;
    service.source.fail_next();
    let Missing::NotRead(why) = service.missing(&gone, Instant::now()).await else {
        panic!("a failed read told");
    };
    assert!(why.contains("reading"), "{why}");
}

#[tokio::test]
async fn a_version_that_cannot_be_used_is_a_verdict_in_the_pass() {
    let r = rig().await;
    let source = Fixed::of(&[]);
    let mut f =
        crate::testing::agent_file("notes", &[("v1", &["/data"]), ("v2", &["/data"])], "v1", 10);
    f.templates[1].template.metadata.atespace = "support".into();
    crate::testing::renamed(&f.agent, &mut f.templates[1]);
    source.0.lock().unwrap().agents.push(Found {
        config_map: "notes".into(),
        file: crate::testing::read(&f),
    });
    let tick = service(r.driver, source).tick().await.unwrap();
    let done = tick.agents[0].templates.as_ref().unwrap();
    assert_eq!(done[0].made, Ok(Made::Created));
    assert!(matches!(done[1].made, Err(Unusable::OtherAtespace { .. })));
    assert_eq!(
        done[1].template.as_deref(),
        Some(f.templates[1].name.as_str())
    );
}

#[tokio::test]
async fn a_pass_stops_when_the_lease_runs_out_in_the_middle() {
    let fake = Fake::new();
    let serving = fake.serve().await;
    let control = Control::connect(&control_config(&serving.uri))
        .await
        .unwrap();
    // A lease that lasts 3 s, acted on for 2, and a call that waits 30 s.
    // The lapse is in real time here: the stand-in's server is real, so
    // tokio's clock cannot be paused. The windows are wide so that a slow
    // runner still reaches the create before acting ends.
    let timing = Timing {
        duration: Duration::from_secs(3),
        renew_every: Duration::from_secs(1),
        attempt: Duration::from_millis(500),
        margin: Duration::from_secs(1),
        look_every: Duration::from_millis(100),
        serve_lead: Duration::from_millis(100),
    };
    let lease = Memory::new();
    let leadership = Arc::new(Leadership::new(
        lease.holder("driver-a", timing.duration),
        timing,
    ));
    leadership.renew().await.unwrap();
    let driver = Driver::new(control, &Name::new("growth").unwrap(), leadership);
    fake.delay("CreateActorTemplate", Duration::from_secs(30));
    let tick = service(driver, Fixed::of(&["notes", "todos"]))
        .tick()
        .await
        .unwrap();
    assert!(
        !tick.leading,
        "it stopped when the lease was no longer its own"
    );
    assert_eq!(
        tick.agents.len(),
        1,
        "todos was left for the replica that holds the lease"
    );
    // The create in flight when acting ended, at 2 s, was given up then, not
    // answered at 30: it reached the server, and the stand-in drops a
    // call its client gave up, so nothing was made. Agent Substrate may still carry such a call
    // out; the next leader's pass finds the template there or makes it.
    let given_up = tick.agents[0].templates.as_ref().unwrap_err();
    assert!(matches!(given_up, Error::NotLeader { .. }), "{given_up:?}");
    assert_eq!(
        fake.most_at_once("CreateActorTemplate"),
        1,
        "it was in flight"
    );
    assert!(fake.templates("growth").is_empty());
}

/// A pass that panics still hands the lease back, and the panic
/// goes on after.
#[tokio::test]
async fn a_pass_that_panics_still_hands_the_lease_back() {
    struct Panics;
    impl AgentSource for Panics {
        async fn agents(&self) -> Result<Loaded, Error> {
            panic!("a pass that panics")
        }
    }
    let r = rig().await;
    let lease = r.lease.clone();
    let leadership = r.driver.leadership().clone();
    let service = Service::new(Arc::new(r.driver), Panics);
    assert_eq!(lease.holder_now().as_deref(), Some("driver-a"));
    let running = tokio::spawn(async move {
        service
            .run(
                Duration::from_secs(30),
                std::future::pending(),
                |_| {},
                |e| panic!("the lease: {e}"),
            )
            .await;
    });
    let ended = running.await.unwrap_err();
    assert!(ended.is_panic(), "the panic goes on");
    assert_eq!(lease.holder_now(), None, "the lease went back");
    assert!(!leadership.acting() && !leadership.serving());
}

#[tokio::test]
async fn the_loop_makes_the_templates_and_gives_the_lease_back_when_stopped() {
    let r = rig().await;
    let lease = r.lease.clone();
    let fake = r.fake.clone();
    let service = service(r.driver, Fixed::of(&["notes"]));
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let passes = Arc::new(Mutex::new(Vec::new()));
    let seen = passes.clone();
    let running = tokio::spawn(async move {
        service
            .run(
                Duration::from_millis(20),
                async {
                    let _ = stopped.await;
                },
                move |tick| seen.lock().unwrap().push(tick.unwrap()),
                |e| panic!("the lease: {e}"),
            )
            .await;
    });
    // Wait for a few passes.
    for _ in 0..200 {
        if passes.lock().unwrap().len() >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(lease.holder_now().as_deref(), Some("driver-a"));
    stop.send(()).unwrap();
    running.await.unwrap();
    let passes = passes.lock().unwrap();
    assert!(passes.len() >= 3);
    assert!(passes.iter().all(|t| t.leading));
    assert_eq!(
        passes[0].agents[0].templates.as_ref().unwrap()[0].made,
        Ok(Made::Created)
    );
    assert_eq!(
        passes[1].agents[0].templates.as_ref().unwrap()[0].made,
        Ok(Made::Existed)
    );
    assert_eq!(fake.count("CreateActorTemplate"), 1);
    assert_eq!(
        lease.holder_now(),
        None,
        "the lease went back with the stop"
    );
}

/// A replica that takes the lease runs a pass at once, not at the end of
/// the time between passes: until a pass of its term has read the files it
/// makes no new session, so that pass comes within a look at the lease and
/// a read. Fails when the loop waits out `every` after a change of leader.
#[tokio::test]
async fn a_pass_runs_as_soon_as_a_term_begins() {
    let r = rig().await;
    let standby = driver_of(&r.control, &r.lease, "driver-b").await;
    let b = service(standby, Fixed::of(&["notes"]));
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let passes = Arc::new(Mutex::new(Vec::new()));
    let seen = passes.clone();
    let running = tokio::spawn(async move {
        b.run(
            Duration::from_secs(600),
            async {
                let _ = stopped.await;
            },
            move |tick| seen.lock().unwrap().push(tick.unwrap().leading),
            |_| {},
        )
        .await;
    });
    let waited = |n: usize| {
        let passes = passes.clone();
        async move {
            for _ in 0..1000 {
                if passes.lock().unwrap().len() >= n {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            false
        }
    };
    assert!(waited(1).await, "the first pass");
    assert_eq!(*passes.lock().unwrap(), [false]);
    r.driver.leadership().give_back().await.unwrap();
    assert!(waited(2).await, "a pass once the standby leads");
    assert_eq!(*passes.lock().unwrap(), [false, true]);
    stop.send(()).unwrap();
    running.await.unwrap();
}

#[tokio::test]
async fn a_standby_keeps_the_last_file_for_a_handover() {
    let r = rig().await;
    let standby = driver_of(&r.control, &r.lease, "driver-b").await;
    let service = service(standby, Fixed::of(&["notes"]));
    // It reads while it waits, and does nothing else.
    let waiting = service.tick().await.unwrap();
    assert!(!waiting.leading && waiting.agents.is_empty());
    assert!(r.fake.calls().is_empty());
    assert!(service.agent(&Name::new("notes").unwrap()).is_some());

    // The file breaks, and the lease changes hands.
    unreadable(&service.source);
    r.driver.leadership().give_back().await.unwrap();
    service.leadership().renew().await.unwrap();
    let tick = service.tick().await.unwrap();
    assert!(tick.leading);
    assert_eq!(tick.agents.len(), 1);
    assert!(tick.agents[0].from_last_file);
    assert_eq!(
        tick.agents[0].templates.as_ref().unwrap()[0].made,
        Ok(Made::Created)
    );
}

// ---- one ConfigMap for each agent ----

/// A ConfigMap named `config_map` whose file is notes' with `versions`.
fn notes_in(config_map: &str, versions: &[(&str, &[&str])]) -> Found {
    Found {
        config_map: config_map.into(),
        file: file("notes", versions, versions[0].0, 10),
    }
}

/// The refused ConfigMaps of a pass, and whether each one's reason names
/// the other ConfigMap given.
fn duplicates(tick: &Tick) -> Vec<(String, bool)> {
    tick.refused
        .iter()
        .map(|r| {
            let other = if r.config_map == "notes" {
                "notes-copy"
            } else {
                "notes"
            };
            (
                r.config_map.clone(),
                r.reason.contains(other) && r.reason.contains("one ConfigMap"),
            )
        })
        .collect()
}

#[tokio::test]
async fn two_config_maps_for_one_agent_from_the_start_serve_neither() {
    let r = rig().await;
    let source = Fixed::of(&["todos"]);
    {
        let mut loaded = source.0.lock().unwrap();
        loaded.agents.push(notes_in("notes", &[("v1", &["/data"])]));
        loaded
            .agents
            .push(notes_in("notes-copy", &[("v2", &["/data"])]));
    }
    let service = service(r.driver, source);
    let tick = service.tick().await.unwrap();
    assert_eq!(
        duplicates(&tick),
        [("notes".to_owned(), true), ("notes-copy".to_owned(), true)]
    );
    assert_eq!(
        tick.agents
            .iter()
            .map(|a| a.agent.as_str())
            .collect::<Vec<_>>(),
        ["todos"],
        "notes is not served"
    );
    assert!(service.agent(&Name::new("notes").unwrap()).is_none());
    assert_eq!(r.fake.templates("growth").len(), 1, "todos' alone");
}

#[tokio::test]
async fn a_second_config_map_for_an_agent_leaves_it_on_its_last_file_until_it_goes() {
    let r = rig().await;
    let fake = r.fake.clone();
    let source = Fixed::of(&[]);
    source
        .0
        .lock()
        .unwrap()
        .agents
        .push(notes_in("notes", &[("v1", &["/data"])]));
    let service = service(r.driver, source);
    service.tick().await.unwrap();
    let good = service.agent(&Name::new("notes").unwrap()).unwrap();

    // A second ConfigMap names notes, with another version.
    service
        .source
        .0
        .lock()
        .unwrap()
        .agents
        .push(notes_in("notes-copy", &[("v2", &["/data"])]));
    let tick = service.tick().await.unwrap();
    assert_eq!(
        duplicates(&tick),
        [("notes".to_owned(), true), ("notes-copy".to_owned(), true)]
    );
    assert_eq!(tick.agents.len(), 1);
    let notes = &tick.agents[0];
    assert!(notes.from_last_file);
    assert_eq!(notes.config_map, "notes");
    assert_eq!(notes.file, good);
    assert_eq!(service.agent(&Name::new("notes").unwrap()), Some(good));
    assert_eq!(fake.templates("growth").len(), 1, "nothing made for v2");

    // The duplicate goes: the one left is read again.
    service
        .source
        .0
        .lock()
        .unwrap()
        .agents
        .retain(|a| a.config_map == "notes");
    let tick = service.tick().await.unwrap();
    assert!(tick.refused.is_empty());
    assert_eq!(tick.agents.len(), 1);
    assert!(!tick.agents[0].from_last_file);
    assert_eq!(tick.agents[0].config_map, "notes");
}

#[tokio::test]
async fn a_config_map_that_cannot_be_read_still_names_its_agent() {
    let r = rig().await;
    // notes-copy is labelled for notes and cannot be read: notes has two
    // ConfigMaps all the same.
    let source = Fixed::of(&["notes"]);
    source.0.lock().unwrap().refused.push(Refused {
        config_map: "notes-copy".into(),
        agent: Some("notes".into()),
        reason: "it has no agent.yaml".into(),
    });
    let tick = service(r.driver, source).tick().await.unwrap();
    assert!(tick.agents.is_empty());
    let refused: Vec<_> = tick.refused.iter().map(|r| r.config_map.as_str()).collect();
    assert_eq!(refused, ["notes", "notes-copy"]);
    assert!(tick.refused[0].reason.contains("notes-copy"));
}

/// A stop is seen at once, not only between passes. A pass whose read
/// hangs (here the team's `ListActors`, for a minute) is given up, the
/// replica stops being ready and acting, and the lease goes back: all well
/// within a pod's grace period, not after the read. The other replica then
/// takes the lease at its next look.
#[tokio::test]
async fn a_stop_during_a_hung_read_gives_the_pass_up_and_hands_the_lease_back() {
    let r = rig().await;
    let lease = r.lease.clone();
    let fake = r.fake.clone();
    let control = r.control.clone();
    let service = Arc::new(service(r.driver, Fixed::of(&["notes"])));
    fake.delay("ListActors", Duration::from_secs(60));
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let running = {
        let service = service.clone();
        tokio::spawn(async move {
            service
                .run(
                    Duration::from_millis(20),
                    async {
                        let _ = stopped.await;
                    },
                    |_| {},
                    |e| panic!("the lease: {e}"),
                )
                .await;
        })
    };
    for _ in 0..500 {
        if fake.in_server("ListActors") == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        fake.in_server("ListActors"),
        1,
        "the pass hangs on its read"
    );
    assert!(service.leadership().serving());
    let asked = std::time::Instant::now();
    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), running)
        .await
        .expect("the stop was seen in the middle of the pass")
        .unwrap();
    assert!(
        asked.elapsed() < Duration::from_secs(5),
        "{:?}",
        asked.elapsed()
    );
    assert!(!service.leadership().serving() && !service.leadership().acting());
    assert_eq!(lease.holder_now(), None, "the lease went back");
    for _ in 0..500 {
        if fake.in_server("ListActors") == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(fake.in_server("ListActors"), 0, "the read was given up");
    // The other replica takes the lease at its next look.
    let other = driver_of(&control, &lease, "driver-b").await;
    assert!(other.leadership().acting());
}

// ---- A renamed ConfigMap, and duplicates across a handover ----

/// The last file is kept by agent. A ConfigMap renamed to one whose
/// file cannot be read yet keeps the agent on the deleted one's last file,
/// and the new one is served once it can be read.
#[tokio::test]
async fn a_config_map_renamed_to_an_unreadable_one_keeps_the_agent_on_the_last_file() {
    let r = rig().await;
    let service = service(r.driver, Fixed::of(&["notes"]));
    service.tick().await.unwrap();
    let good = service.agent(&Name::new("notes").unwrap()).unwrap();
    {
        let mut loaded = service.source.0.lock().unwrap();
        loaded.agents.clear();
        loaded.refused.push(Refused {
            config_map: "notes-renamed".into(),
            agent: Some("notes".into()),
            reason: "settings.atOnce: at least 1".into(),
        });
    }
    let tick = service.tick().await.unwrap();
    assert_eq!(tick.agents.len(), 1);
    assert!(tick.agents[0].from_last_file);
    assert_eq!(tick.agents[0].config_map, "notes", "the deleted one's");
    assert_eq!(tick.agents[0].file, good);
    assert_eq!(tick.refused[0].config_map, "notes-renamed");
    // Once it can be read, the new one is served.
    {
        let mut loaded = service.source.0.lock().unwrap();
        loaded.refused.clear();
        loaded
            .agents
            .push(notes_in("notes-renamed", &[("v1", &["/data"])]));
    }
    let tick = service.tick().await.unwrap();
    assert!(!tick.agents[0].from_last_file);
    assert_eq!(tick.agents[0].config_map, "notes-renamed");
}

/// A standby that read one ConfigMap for an agent, then sees a
/// second one name it, takes the lease: it serves the agent from its last
/// file, and reports both ConfigMaps, as the leader before it did.
#[tokio::test]
async fn duplicates_across_a_handover_leave_the_agent_on_the_last_file() {
    let r = rig().await;
    let standby = driver_of(&r.control, &r.lease, "driver-b").await;
    let source = Fixed::of(&[]);
    source
        .0
        .lock()
        .unwrap()
        .agents
        .push(notes_in("notes", &[("v1", &["/data"])]));
    let service = service(standby, source);
    service.tick().await.unwrap();
    let good = service.agent(&Name::new("notes").unwrap()).unwrap();
    service
        .source
        .0
        .lock()
        .unwrap()
        .agents
        .push(notes_in("notes-copy", &[("v2", &["/data"])]));
    let waiting = service.tick().await.unwrap();
    assert!(!waiting.leading);
    r.driver.leadership().give_back().await.unwrap();
    service.leadership().renew().await.unwrap();
    let tick = service.tick().await.unwrap();
    assert!(tick.leading);
    assert_eq!(
        duplicates(&tick),
        [("notes".to_owned(), true), ("notes-copy".to_owned(), true)]
    );
    assert_eq!(tick.agents.len(), 1);
    assert!(tick.agents[0].from_last_file);
    assert_eq!(tick.agents[0].file, good);
    assert_eq!(r.fake.templates("growth").len(), 1, "nothing made for v2");
}

// ---- The pass's Events ----

/// A pass writes a version that cannot be used, a template it
/// created, a file it could not take (again each window while it
/// lasts, so a stale last file is reminded), and the lease's taking. In
/// real time, with a window of 200 ms.
#[tokio::test]
async fn a_pass_writes_its_events_and_reminds_a_stale_last_file() {
    let mut r = rig().await;
    let written = crate::driver::tests::add_events(&mut r.driver, Duration::from_millis(200));
    let source = Fixed::of(&["todos"]);
    let mut f =
        crate::testing::agent_file("notes", &[("v1", &["/data"]), ("v2", &["/data"])], "v1", 10);
    f.templates[1].template.metadata.atespace = "support".into();
    crate::testing::renamed(&f.agent, &mut f.templates[1]);
    source.0.lock().unwrap().agents.push(Found {
        config_map: "notes-cm".into(),
        file: crate::testing::read(&f),
    });
    let service = service(r.driver, source);
    let events = service.driver().events().unwrap().clone();
    service.tick().await.unwrap();
    events.settled().await;
    let mut reasons = written.reasons();
    reasons.sort();
    assert_eq!(
        reasons,
        [
            "LeaseTaken",
            "TemplateCreated",
            "TemplateCreated",
            "VersionUnusable"
        ]
    );
    let unusable = written
        .creates()
        .into_iter()
        .find(|e| e.reason.as_deref() == Some("VersionUnusable"))
        .unwrap();
    assert_eq!(
        unusable.involved_object.name.as_deref(),
        Some("notes-cm"),
        "on the agent's own ConfigMap"
    );
    assert!(unusable.message.unwrap().contains("support"));

    // notes' file cannot be taken now: written, and reminded.
    {
        let mut loaded = service.source.0.lock().unwrap();
        loaded.agents.retain(|a| a.config_map != "notes-cm");
        loaded.refused.push(Refused {
            config_map: "notes-cm".into(),
            agent: Some("notes".into()),
            reason: "settings.atOnce: at least 1".into(),
        });
    }
    service.tick().await.unwrap();
    events.settled().await;
    let stale = written
        .creates()
        .into_iter()
        .find(|e| e.reason.as_deref() == Some("FileNotTaken"))
        .unwrap();
    assert!(
        stale
            .message
            .unwrap()
            .contains("served from the last file read"),
    );
    tokio::time::sleep(Duration::from_millis(250)).await;
    service.tick().await.unwrap();
    events.settled().await;
    let name = stale.metadata.name.unwrap();
    assert!(
        written
            .patches()
            .iter()
            .any(|(n, count, _)| *n == name && *count >= 2),
        "reminded: {:?}",
        written.patches()
    );
    // The lease's taking is written once for its term.
    assert_eq!(
        written
            .reasons()
            .iter()
            .filter(|r| r.as_str() == "LeaseTaken")
            .count(),
        1
    );
}

/// The calls that change a session's version or a template's life.
fn version_writes(fake: &Fake) -> Vec<String> {
    fake.calls()
        .into_iter()
        .filter(|c| ["UpdateActor", "DeleteActorTemplate", "DeleteActor"].contains(&c.as_str()))
        .collect()
}

/// An agent whose file has one version, no "move everyone" mark and no
/// retire mark is served as before: its sessions are suspended, resumed
/// and reverted on their template, and the passes move, end and delete
/// nothing.
#[tokio::test]
async fn an_agent_with_one_version_no_mark_and_no_retire_changes_as_before() {
    use tenir_substrate::control::{ActorExt, ate};

    let r = rig().await;
    let fake = r.fake.clone();
    let service = service(r.driver, Fixed::of(&["notes"]));
    service.tick().await.unwrap();
    let agent = service.agent(&Name::new("notes").unwrap()).unwrap();
    let c = tenir_record::agent::Caller::parse("support/nightly-triage").unwrap();
    let driver = service.driver().clone();
    let a = driver
        .open_session(&agent, &session(&c, "a").ask())
        .await
        .unwrap()
        .actor
        .name()
        .to_owned();
    let template = fake.actor("growth", &a).unwrap().template().to_owned();
    for why in [
        crate::driver::SuspendFor::Idle,
        crate::driver::SuspendFor::Save,
    ] {
        assert_eq!(fake.request("growth", &a).status, 200);
        driver.suspend(&agent, &a, why).await.unwrap();
        let tick = service.tick().await.unwrap();
        assert_eq!(
            tick.agents[0].versions,
            Some(Ok(crate::driver::VersionsPass::default()))
        );
    }
    assert_eq!(fake.request("growth", &a).status, 200);
    fake.set_state("growth", &a, ate::ActorState::Crashed);
    driver
        .revert(&agent, &a, crate::driver::RevertFor::Crash)
        .await
        .unwrap();
    service.tick().await.unwrap();
    assert_eq!(fake.actor("growth", &a).unwrap().template(), template);
    assert_eq!(fake.templates("growth"), [template]);
    assert!(version_writes(&fake).is_empty(), "{:?}", fake.calls());
}

/// An agent served from its last file, because its ConfigMap's file cannot
/// be taken now, gets nothing done about its versions: its last file may
/// name templates or carry a retire mark that the ConfigMap no longer
/// does. Fails when a pass acts on a last file.
#[tokio::test]
async fn an_agent_served_from_its_last_file_has_nothing_ended_or_deleted() {
    let r = rig().await;
    let fake = r.fake.clone();
    let source = Fixed::of(&["notes"]);
    {
        let mut loaded = source.0.lock().unwrap();
        let mut f = crate::testing::agent_file("notes", &[("v1", &["/data"])], "v1", 10);
        f.retire = true;
        loaded.agents[0].file = crate::testing::read(&f);
    }
    let service = service(r.driver, source);
    // Served once from the file that is the last one after.
    service.tick().await.unwrap();
    // A session, and a template of a version the file does not name with
    // no session on it.
    let other = file("notes", &[("v2", &["/data"]), ("v3", &["/data"])], "v2", 10);
    service.driver().ensure_templates(&other).await.unwrap();
    let c = tenir_record::agent::Caller::parse("support/nightly-triage").unwrap();
    service
        .driver()
        .open_session(&other, &session(&c, "a").ask())
        .await
        .unwrap();
    unreadable(&service.source);
    fake.forget_calls();
    let tick = service.tick().await.unwrap();
    assert!(tick.agents[0].from_last_file && tick.agents[0].file.retire);
    assert_eq!(tick.agents[0].versions, None);
    assert!(version_writes(&fake).is_empty(), "{:?}", fake.calls());
    assert_eq!(fake.actors("growth").len(), 1);
}

/// The templates of an agent that no ConfigMap names any more go once two
/// passes in a row of the term, whose reads succeeded, find no actor on
/// them: not after one pass, not across a pass that could not read, not
/// across a change of term. A template whose name has not a template's
/// shape stays, and so does the template of an agent still served. Each
/// delete is said on the driver's Lease. Fails when any one of these is
/// not waited for, or when a name of another shape is taken for a
/// template's.
#[tokio::test]
async fn a_template_of_an_agent_no_config_map_names_goes_after_two_passes_in_a_row() {
    let mut r = rig().await;
    let written = add_events(&mut r.driver, Duration::from_millis(10));
    let fake = r.fake.clone();
    let service = service(r.driver, Fixed::of(&["notes", "todos"]));
    assert!(service.tick().await.unwrap().leading);
    let todos = fake
        .templates("growth")
        .into_iter()
        .find(|t| t.starts_with("todos-"))
        .unwrap();
    // Another object of the team's atespace, whose name has not the shape
    // of a template's.
    let mut other = fake.template("growth", &todos).unwrap();
    other.metadata.as_mut().unwrap().name = "todos-notahash".to_owned();
    r.control.create_template(&other).await.unwrap();
    service
        .source
        .0
        .lock()
        .unwrap()
        .agents
        .retain(|a| a.config_map != "todos");
    let left = |name: &str| fake.templates("growth").iter().any(|t| t == name);

    assert!(service.tick().await.unwrap().leading);
    assert!(left(&todos), "after one pass");
    service.source.fail_next();
    assert!(service.tick().await.is_err());
    assert!(service.tick().await.unwrap().leading);
    assert!(left(&todos), "a pass that could not read came in between");
    service.leadership().give_back().await.unwrap();
    service.leadership().renew().await.unwrap();
    assert!(service.tick().await.unwrap().leading);
    assert!(left(&todos), "a change of term came in between");
    assert!(service.tick().await.unwrap().leading);
    assert!(!left(&todos), "two passes in a row");
    assert!(left("todos-notahash"), "not a template's name");
    assert_eq!(fake.templates("growth").len(), 2, "notes' stays");

    service.driver().events().unwrap().settled().await;
    let said: Vec<_> = written
        .creates()
        .into_iter()
        .filter(|e| e.reason.as_deref() == Some("TemplateDeleted"))
        .collect();
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!(said[0].involved_object.kind.as_deref(), Some("Lease"));
    assert!(
        said[0]
            .message
            .as_deref()
            .unwrap_or_default()
            .contains(&todos),
        "{said:?}"
    );
}

/// A template a session is on stays when its agent's file is gone: the
/// session left behind is not ended, and keeps its template. Fails when a
/// pass deletes a template an actor is on.
#[tokio::test]
async fn a_template_a_session_is_on_stays_when_its_agent_s_file_is_gone() {
    let r = rig().await;
    let fake = r.fake.clone();
    let service = service(r.driver, Fixed::of(&["notes", "todos"]));
    assert!(service.tick().await.unwrap().leading);
    let file = service.agent(&Name::new("todos").unwrap()).unwrap();
    let c = tenir_record::agent::Caller::parse("support/nightly-triage").unwrap();
    service
        .driver()
        .open_session(&file, &session(&c, "s").ask())
        .await
        .unwrap();
    service
        .source
        .0
        .lock()
        .unwrap()
        .agents
        .retain(|a| a.config_map != "todos");
    fake.forget_calls();
    for _ in 0..3 {
        assert!(service.tick().await.unwrap().leading);
    }
    assert_eq!(fake.count("DeleteActorTemplate"), 0);
    assert_eq!(fake.templates("growth").len(), 2);
    assert_eq!(fake.actors("growth").len(), 1);
}

/// An agent whose ConfigMap cannot be read keeps its templates: served from
/// its last file, or named by the ConfigMap's label alone, with no file of
/// it ever served. Fails when a pass deletes a template of an agent that a
/// ConfigMap it read still names.
#[tokio::test]
async fn an_agent_whose_config_map_cannot_be_read_keeps_its_templates() {
    let r = rig().await;
    let fake = r.fake.clone();
    let service = service(r.driver, Fixed::of(&["notes", "todos"]));
    assert!(service.tick().await.unwrap().leading);
    // The templates of drafts, whose ConfigMap no pass could read.
    let drafts = file("drafts", &[("v1", &["/data"])], "v1", 10);
    service.driver().ensure_templates(&drafts).await.unwrap();
    assert_eq!(fake.templates("growth").len(), 3);
    unreadable(&service.source);
    {
        let mut loaded = service.source.0.lock().unwrap();
        loaded.refused.push(Refused {
            config_map: "drafts".into(),
            agent: Some("drafts".into()),
            reason: "settings.atOnce: at least 1".into(),
        });
        loaded.agents.retain(|a| a.config_map != "todos");
        loaded.refused.push(Refused {
            config_map: "todos-renamed".into(),
            agent: Some("todos".into()),
            reason: "settings.atOnce: at least 1".into(),
        });
    }
    fake.forget_calls();
    for _ in 0..3 {
        assert!(service.tick().await.unwrap().leading);
    }
    assert_eq!(fake.templates("growth").len(), 3);
    assert!(version_writes(&fake).is_empty(), "{:?}", fake.calls());
}

/// A template with the shape of AX's task templates (`<task>-tmpl-<8 hex>`)
/// in the team's atespace, with no actor on it, stays across any number of
/// passes, and so does an agent's template that no file this replica read
/// ever named: the driver deletes only what it saw in an agent's file. Both
/// are said in the log as left. Fails when a template is taken for an
/// agent's by its name alone.
#[tokio::test]
async fn a_template_the_driver_never_saw_in_a_file_stays() {
    let r = rig().await;
    let fake = r.fake.clone();
    let service = service(r.driver, Fixed::of(&["notes"]));
    assert!(service.tick().await.unwrap().leading);
    let notes = fake.templates("growth")[0].clone();
    let mut task = fake.template("growth", &notes).unwrap();
    let ax = "echo-s91f434-20261123t160946-d0d8-tmpl-5b8411c2";
    task.metadata.as_mut().unwrap().name = ax.to_owned();
    r.control.create_template(&task).await.unwrap();
    let drafts = file("drafts", &[("v1", &["/data"])], "v1", 10);
    service.driver().ensure_templates(&drafts).await.unwrap();
    assert_eq!(fake.templates("growth").len(), 3);
    fake.forget_calls();
    for _ in 0..4 {
        assert!(service.tick().await.unwrap().leading);
    }
    assert_eq!(fake.count("DeleteActorTemplate"), 0);
    assert_eq!(fake.templates("growth").len(), 3);
    assert_eq!(service.left_said.lock().unwrap().len(), 2);
    assert!(service.left_said.lock().unwrap().contains(ax));
}

/// What a replica keeps of the agents that dropped out of the files is
/// bounded: at most [`GONE_AGENTS`] agents, the one that dropped out first
/// forgotten first, and [`GONE_NAMES`] names of each, the first in the
/// order of their names. An agent named again is forgotten, and so is one
/// whose templates are all gone, with its lock. Fails when the memory grows
/// past a bound, or keeps an agent named again.
#[tokio::test]
async fn what_a_replica_keeps_of_agents_gone_is_bounded() {
    let r = rig().await;
    let fake = r.fake.clone();
    let service = service(r.driver, Fixed::of(&[]));
    let last = |agent: &str, versions: usize| {
        let names: Vec<String> = (0..versions).map(|i| format!("v{i}")).collect();
        // Each version keeps a directory of its own, so that each has a
        // template of its own.
        let dirs: Vec<String> = names.iter().map(|n| format!("/{n}")).collect();
        let dirs: Vec<[&str; 1]> = dirs.iter().map(|d| [d.as_str()]).collect();
        let versions: Vec<(&str, &[&str])> = names
            .iter()
            .zip(&dirs)
            .map(|(n, d)| (n.as_str(), &d[..]))
            .collect();
        (
            Name::new(agent).unwrap(),
            Last {
                config_map: agent.to_owned(),
                file: Arc::new(file(agent, &versions, "v0", 10)),
            },
        )
    };
    let none: BTreeMap<Name, Last> = BTreeMap::new();
    let nobody: BTreeMap<Name, BTreeSet<String>> = BTreeMap::new();
    // The first to drop out has more versions than are kept.
    let first: BTreeMap<Name, Last> = [last("first", GONE_NAMES + 4)].into_iter().collect();
    service.note_gone(&first, &none, &nobody);
    let kept = service.gone().agents[&Name::new("first").unwrap()]
        .1
        .clone();
    let mut all: Vec<String> = first[&Name::new("first").unwrap()]
        .file
        .versions
        .iter()
        .filter_map(|v| v.name.clone())
        .collect();
    all.sort();
    all.dedup();
    assert!(all.len() > GONE_NAMES, "{all:?}");
    assert_eq!(kept.len(), GONE_NAMES);
    assert_eq!(kept.into_iter().collect::<Vec<_>>(), all[..GONE_NAMES]);
    let others: BTreeMap<Name, Last> = (0..GONE_AGENTS)
        .map(|i| last(&format!("agent{i}"), 1))
        .collect();
    service.note_gone(&others, &none, &nobody);
    assert_eq!(service.gone().agents.len(), GONE_AGENTS);
    assert!(
        !service
            .gone()
            .agents
            .contains_key(&Name::new("first").unwrap()),
        "the first to drop out goes first"
    );
    // Named again: forgotten.
    let named: BTreeMap<Name, BTreeSet<String>> = [(Name::new("agent0").unwrap(), BTreeSet::new())]
        .into_iter()
        .collect();
    service.note_gone(&none, &none, &named);
    assert_eq!(service.gone().agents.len(), GONE_AGENTS - 1);
    // A pass that finds none of an agent's templates forgets it.
    assert!(service.tick().await.unwrap().leading);
    assert!(fake.templates("growth").is_empty());
    assert!(service.gone().agents.is_empty());
}

/// The memory of agents that dropped out keeps the names of versions whose
/// template read from the file: the driver made those. A version whose
/// entry failed to read never had a template made, so its name is not kept,
/// whatever Agent Substrate holds under it. Fails when the name of a version
/// whose template did not read is kept.
#[tokio::test]
async fn the_memory_of_agents_gone_keeps_only_templates_the_driver_made() {
    let r = rig().await;
    let service = service(r.driver, Fixed::of(&[]));
    let mut f = file(
        "notes",
        &[("v1", &["/a"]), ("v2", &["/b"]), ("v3", &["/c"])],
        "v1",
        10,
    );
    let read = f.versions[0].name.clone().unwrap();
    let broken = f.versions[1].name.clone().unwrap();
    f.versions[1].template = Err(vec![tenir_record::FieldError::new(
        "templates[1]",
        "cannot be read",
    )]);
    f.versions[2].template = Err(vec![tenir_record::FieldError::new(
        "templates[2]",
        "cannot be read",
    )]);
    let notes = Name::new("notes").unwrap();
    let before: BTreeMap<Name, Last> = [(
        notes.clone(),
        Last {
            config_map: "notes".to_owned(),
            file: Arc::new(f),
        },
    )]
    .into_iter()
    .collect();
    service.note_gone(&before, &BTreeMap::new(), &BTreeMap::new());
    let kept = service.gone().agents[&notes].1.clone();
    assert_eq!(kept.into_iter().collect::<Vec<_>>(), [read]);
    assert!(
        !service.gone().agents[&notes].1.contains(&broken),
        "the name of a version that did not read is kept"
    );
}

/// The lock of an agent that is gone does not stay: not when the memory's
/// bound pushes the agent out, and not when it dropped out with no version
/// to name. Fails when either lock stays.
#[tokio::test]
async fn the_lock_of_an_agent_pushed_out_of_the_memory_or_with_no_name_is_forgotten() {
    let r = rig().await;
    let service = service(r.driver, Fixed::of(&[]));
    let last = |agent: &str| {
        (
            Name::new(agent).unwrap(),
            Last {
                config_map: agent.to_owned(),
                file: Arc::new(file(agent, &[("v1", &["/a"])], "v1", 10)),
            },
        )
    };
    let none: BTreeMap<Name, Last> = BTreeMap::new();
    let nobody: BTreeMap<Name, BTreeSet<String>> = BTreeMap::new();
    let lock = |agent: &Name| {
        let driver = service.driver();
        let agent = agent.clone();
        async move { drop(driver.hold_lock(&agent).await) }
    };
    // Pushed out by the bound: the first to drop out goes, with its lock.
    let first = Name::new("first").unwrap();
    lock(&first).await;
    service.note_gone(&[last("first")].into_iter().collect(), &none, &nobody);
    assert!(service.driver().has_lock(&first));
    let others: BTreeMap<Name, Last> = (0..GONE_AGENTS)
        .map(|i| last(&format!("agent{i}")))
        .collect();
    service.note_gone(&others, &none, &nobody);
    assert!(!service.gone().agents.contains_key(&first));
    assert!(!service.driver().has_lock(&first), "the lock stays");
    // No version to name: nothing is kept, so the lock is not either.
    let bare = Name::new("bare").unwrap();
    lock(&bare).await;
    let mut f = file("bare", &[("v1", &["/a"])], "v1", 10);
    f.versions[0].name = None;
    let before: BTreeMap<Name, Last> = [(
        bare.clone(),
        Last {
            config_map: "bare".to_owned(),
            file: Arc::new(f),
        },
    )]
    .into_iter()
    .collect();
    service.note_gone(&before, &none, &nobody);
    assert!(!service.gone().agents.contains_key(&bare));
    assert!(!service.driver().has_lock(&bare), "the lock stays");
}

/// Once an agent's templates are gone, the replica forgets the agent, and
/// its lock. Fails when an agent's lock outlives the agent.
#[tokio::test]
async fn an_agent_whose_templates_went_is_forgotten_with_its_lock() {
    let r = rig().await;
    let fake = r.fake.clone();
    let service = service(r.driver, Fixed::of(&["notes", "todos"]));
    assert!(service.tick().await.unwrap().leading);
    let file = service.agent(&Name::new("todos").unwrap()).unwrap();
    let c = tenir_record::agent::Caller::parse("support/nightly-triage").unwrap();
    let s = service
        .driver()
        .open_session(&file, &session(&c, "s").ask())
        .await
        .unwrap();
    service
        .driver()
        .end_session(&file, s.actor.name(), crate::driver::EndFor::Caller)
        .await
        .unwrap();
    let todos = Name::new("todos").unwrap();
    assert!(service.driver().has_lock(&todos));
    service
        .source
        .0
        .lock()
        .unwrap()
        .agents
        .retain(|a| a.config_map != "todos");
    for _ in 0..3 {
        assert!(service.tick().await.unwrap().leading);
    }
    assert_eq!(fake.templates("growth").len(), 1);
    assert!(service.gone().agents.is_empty());
    assert!(!service.driver().has_lock(&todos));
}

/// Serves `file` as the only agent of `source`'s next reads.
fn serve(source: &Fixed, file: DriverFile) {
    let mut loaded = source.0.lock().unwrap();
    loaded.agents = vec![Found {
        config_map: file.agent.as_str().to_owned(),
        file,
    }];
}

/// A replica that led, lost the lease while the agent's file dropped a
/// version, and leads again holds a move to no file of its earlier lead: a
/// move with its old file, which marks the dropped version, waits for a
/// pass of the new term and then moves nothing; it makes that version's
/// template nowhere again and points no session at it. Fails when a move
/// goes ahead before a pass of the term.
#[tokio::test]
async fn a_replica_that_leads_again_holds_a_move_to_the_file_it_read_as_a_standby() {
    use tenir_substrate::control::ActorExt;

    let r = rig().await;
    let fake = r.fake.clone();
    let both = file("notes", &[("v1", &["/data"]), ("v2", &["/data"])], "v1", 10);
    let only_v1 = file("notes", &[("v1", &["/data"])], "v1", 10);
    let mut marked =
        crate::testing::agent_file("notes", &[("v1", &["/data"]), ("v2", &["/data"])], "v1", 10);
    marked.settings.new_sessions = Name::new("v2").unwrap();
    marked.settings.move_everyone = Some(Name::new("v2").unwrap());
    let marked = crate::testing::read(&marked);
    let v2 = marked
        .usable(&Name::new("v2").unwrap())
        .unwrap()
        .name
        .clone();

    let standby = driver_of(&r.control, &r.lease, "driver-b").await;
    let a = service(r.driver, Fixed::of(&[]));
    let b = service(standby, Fixed::of(&[]));
    serve(&a.source, both.clone());
    serve(&b.source, both.clone());
    assert!(a.tick().await.unwrap().leading);
    let c = tenir_record::agent::Caller::parse("support/nightly-triage").unwrap();
    // On v1, as the file gives new sessions.
    let session_a = a
        .driver()
        .open_session(&both, &session(&c, "s").ask())
        .await
        .unwrap()
        .actor
        .name()
        .to_owned();
    assert!(fake.templates("growth").contains(&v2));

    // B leads while the file drops v2, and deletes its template.
    a.leadership().give_back().await.unwrap();
    b.leadership().renew().await.unwrap();
    serve(&b.source, only_v1.clone());
    assert!(b.tick().await.unwrap().leading);
    assert!(!fake.templates("growth").contains(&v2));
    // A reads the same file as a standby, then leads again.
    serve(&a.source, only_v1);
    assert!(!a.tick().await.unwrap().leading);
    b.leadership().give_back().await.unwrap();
    a.leadership().renew().await.unwrap();

    fake.forget_calls();
    let early = a.driver().move_everyone(&marked, &session_a).await;
    assert!(
        matches!(early, Err(Error::FilesNotRead { .. })),
        "{early:?}"
    );
    assert!(a.tick().await.unwrap().leading);
    fake.forget_calls();
    assert_eq!(
        a.driver().move_everyone(&marked, &session_a).await.unwrap(),
        crate::driver::Move::Stays
    );
    assert_eq!(fake.count("CreateActorTemplate"), 0);
    assert_eq!(fake.count("UpdateActor"), 0);
    assert!(!fake.templates("growth").contains(&v2));
    assert_ne!(
        fake.actor("growth", &session_a).unwrap().template(),
        v2.as_str()
    );
}

/// The retire mark holds from the pass that reads it, before that pass's
/// own calls to Agent Substrate: while the pass waits for its list of the
/// team's actors, an open whose request took the agent's file before the
/// mark is refused as a retiring agent's, and makes nothing. Fails when the
/// pass no longer records the files it serves.
#[tokio::test]
async fn a_pass_carries_the_retire_mark_before_its_own_calls() {
    use tenir_substrate::control::ActorExt;

    let r = rig().await;
    let fake = r.fake.clone();
    let before = file("notes", &[("v1", &["/data"])], "v1", 10);
    let mut marked = crate::testing::agent_file("notes", &[("v1", &["/data"])], "v1", 10);
    marked.retire = true;
    let marked = crate::testing::read(&marked);
    let a = service(r.driver, Fixed::of(&[]));
    serve(&a.source, before.clone());
    assert!(a.tick().await.unwrap().leading);
    let c = tenir_record::agent::Caller::parse("support/nightly-triage").unwrap();
    // A session made in this term: the agent's count is known, and an open
    // lists nothing.
    let made = a
        .driver()
        .open_session(&before, &session(&c, "s").ask())
        .await
        .unwrap()
        .actor
        .name()
        .to_owned();
    serve(&a.source, marked);
    fake.forget_calls();
    fake.delay("ListActors", Duration::from_millis(300));
    let opening = async {
        while fake.in_server("ListActors") == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        a.driver()
            .open_session(&before, &session(&c, "late").ask())
            .await
    };
    let (tick, late) = tokio::join!(a.tick(), opening);
    assert!(tick.unwrap().leading);
    let late = late.unwrap_err();
    assert!(
        matches!(late, crate::ask::OpenError::Retiring { .. }),
        "{late:?}"
    );
    assert_eq!(fake.count("CreateActor"), 0);
    // The pass ends the session made before; no other was made.
    assert!(
        fake.actors("growth").iter().all(|a| a.name() == made),
        "{:?}",
        fake.actors("growth")
    );
}

/// Agents given as [`Fixed`] gives them, whose next read, once
/// [`Gated::hold_next`] is called, waits until [`Gated::release`].
struct Gated {
    fixed: Fixed,
    hold: std::sync::atomic::AtomicBool,
    open: tokio::sync::Notify,
}

impl Gated {
    fn of(agents: &[&str]) -> Self {
        Self {
            fixed: Fixed::of(agents),
            hold: std::sync::atomic::AtomicBool::new(false),
            open: tokio::sync::Notify::new(),
        }
    }

    fn hold_next(&self) {
        self.hold.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Lets the held read go on.
    fn release(&self) {
        self.open.notify_one();
    }

    /// Waits until the held read has begun.
    async fn held(&self) {
        while self.hold.load(std::sync::atomic::Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

impl AgentSource for Gated {
    async fn agents(&self) -> Result<Loaded, Error> {
        if self.hold.swap(false, std::sync::atomic::Ordering::SeqCst) {
            self.open.notified().await;
        }
        self.fixed.agents().await
    }
}

/// Whether each pass led, or the error of one that failed, in order.
type Passes = Arc<Mutex<Vec<Result<bool, String>>>>;

/// Runs `service`'s loop, with `every` between passes, and keeps its
/// [`Passes`]; with the sender that stops it, and its task.
fn run_kept<S: AgentSource + Send + Sync + 'static>(
    service: Arc<Service<S, MemoryLease>>,
    every: Duration,
) -> (
    Passes,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let passes = Arc::new(Mutex::new(Vec::new()));
    let seen = passes.clone();
    let running = tokio::spawn(async move {
        service
            .run(
                every,
                async {
                    let _ = stopped.await;
                },
                move |tick| {
                    seen.lock()
                        .unwrap()
                        .push(tick.map(|t| t.leading).map_err(|e| e.to_string()))
                },
                |_| {},
            )
            .await;
    });
    (passes, stop, running)
}

/// Waits until `passes` holds a pass that `done` takes, for at most
/// `within`, and says whether it came.
async fn came(
    passes: &Mutex<Vec<Result<bool, String>>>,
    within: Duration,
    done: impl Fn(&Result<bool, String>) -> bool,
) -> bool {
    let until = Instant::now() + within;
    while Instant::now() < until {
        if passes.lock().unwrap().iter().any(&done) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

/// A new leader whose first read of the ConfigMaps fails tries it again
/// after [`PASS_RETRY`], not after the time between passes: meanwhile a
/// new session is answered "try again later" and a session that exists is
/// found; once a read succeeds, new sessions open. Fails when a failed
/// first read of a term waits for the next pass.
#[tokio::test]
async fn a_failed_first_read_of_a_term_is_tried_again_after_a_short_pause() {
    use tenir_substrate::control::ActorExt;

    let r = rig().await;
    let notes = file("notes", &[("v1", &["/data"])], "v1", 10);
    let c = tenir_record::agent::Caller::parse("support/nightly-triage").unwrap();
    // A session that exists, made by the leader.
    let a = service(r.driver, Fixed::of(&["notes"]));
    assert!(a.tick().await.unwrap().leading);
    let kept = a
        .driver()
        .open_session(&notes, &session(&c, "kept").ask())
        .await
        .unwrap()
        .actor
        .name()
        .to_owned();
    let standby = driver_of(&r.control, &r.lease, "driver-b").await;
    let b = Arc::new(service(standby, Fixed::of(&["notes"])));
    let (passes, stop, running) = run_kept(b.clone(), Duration::from_secs(600));
    assert!(came(&passes, Duration::from_secs(5), |p| *p == Ok(false)).await);
    // B's first read as the leader fails.
    b.source.fail_next();
    a.leadership().give_back().await.unwrap();
    assert!(came(&passes, Duration::from_secs(5), Result::is_err).await);
    let failed_at = Instant::now();
    let early = b
        .driver()
        .open_session(&notes, &session(&c, "new").ask())
        .await;
    if !b.driver().files_of_term() {
        assert!(
            matches!(
                &early,
                Err(crate::ask::OpenError::Later(Error::FilesNotRead { .. }))
            ),
            "{early:?}"
        );
    }
    let found = b
        .driver()
        .open_session(&notes, &session(&c, "kept").ask())
        .await
        .unwrap();
    assert_eq!((found.actor.name(), found.created), (kept.as_str(), false));
    assert!(
        came(&passes, PASS_RETRY * 3, |p| *p == Ok(true)).await,
        "{:?}",
        passes.lock().unwrap()
    );
    assert!(failed_at.elapsed() < PASS_RETRY * 3);
    let opened = b
        .driver()
        .open_session(&notes, &session(&c, "later").ask())
        .await
        .unwrap();
    assert!(opened.created);
    stop.send(()).unwrap();
    running.await.unwrap();
}

/// A pass under way when a term begins, whose read began before it, does
/// not hold the term's own pass back: it is given up, and the term's pass
/// runs at once. Fails when the loop waits for the pass under way.
#[tokio::test]
async fn a_pass_under_way_when_a_term_begins_gives_way_to_the_term_s_pass() {
    let r = rig().await;
    let standby = driver_of(&r.control, &r.lease, "driver-b").await;
    let source = Gated::of(&["notes"]);
    // B's first read, as a standby, hangs.
    source.hold_next();
    let b = Arc::new(Service::new(Arc::new(standby), source));
    let (passes, stop, running) = run_kept(b.clone(), Duration::from_secs(600));
    while b.source.hold.load(std::sync::atomic::Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    r.driver.leadership().give_back().await.unwrap();
    assert!(
        came(&passes, Duration::from_secs(5), |p| *p == Ok(true)).await,
        "{:?}",
        passes.lock().unwrap()
    );
    assert!(b.driver().files_of_term());
    stop.send(()).unwrap();
    running.await.unwrap();
}

/// A pass whose read began in one term makes nothing in the next, in this
/// order: A's read hangs; A's lease lapses; B takes it, reads the retire
/// mark, finds nothing left, says `Retired` and hands the lease back once
/// the keeper has deleted the ConfigMap; A leads again in a new term, and
/// its read comes back with the file from before the mark. That pass makes
/// no template, and an open with that file makes none either. Fails when a
/// pass goes on with its agents in a term its read did not begin in.
#[tokio::test]
async fn a_pass_that_runs_on_into_a_new_term_makes_nothing_from_its_read() {
    let r = rig().await;
    let fake = r.fake.clone();
    let before = file("notes", &[("v1", &["/data"])], "v1", 10);
    let mut marked = crate::testing::agent_file("notes", &[("v1", &["/data"])], "v1", 10);
    marked.retire = true;
    let marked = crate::testing::read(&marked);
    let standby = driver_of(&r.control, &r.lease, "driver-b").await;
    let a = Arc::new(Service::new(Arc::new(r.driver), Gated::of(&[])));
    serve(&a.source.fixed, before.clone());
    assert!(a.tick().await.unwrap().leading);
    assert_eq!(fake.templates("growth").len(), 1);
    let b = service(standby, Fixed::of(&[]));
    serve(&b.source, marked);

    a.source.hold_next();
    let passing = {
        let a = a.clone();
        tokio::spawn(async move { a.tick().await })
    };
    a.source.held().await;
    // A's lease lapses, and B retires the agent.
    a.leadership().give_back().await.unwrap();
    b.leadership().renew().await.unwrap();
    assert!(b.tick().await.unwrap().leading);
    assert!(fake.templates("growth").is_empty());
    // The keeper deletes the ConfigMap, B hands the lease back, and A leads
    // again.
    b.source.0.lock().unwrap().agents.clear();
    assert!(b.tick().await.unwrap().leading);
    b.leadership().give_back().await.unwrap();
    a.leadership().renew().await.unwrap();
    fake.forget_calls();
    a.source.release();
    let tick = passing.await.unwrap().unwrap();
    assert!(!tick.leading, "{tick:?}");
    let c = tenir_record::agent::Caller::parse("support/nightly-triage").unwrap();
    let late = a
        .driver()
        .open_session(&before, &session(&c, "late").ask())
        .await
        .unwrap_err();
    assert!(matches!(late, crate::ask::OpenError::Later(_)), "{late:?}");
    assert_eq!(fake.count("CreateActorTemplate"), 0);
    assert!(fake.templates("growth").is_empty() && fake.actors("growth").is_empty());
}

/// A pass reads the term, and whether this replica acts, before it reads
/// the files: a standby whose read is under way when it takes the lease
/// serves those files as read while it did not act, and makes no new
/// session from them until a pass of its term has read the files again.
/// Fails when the pass asks after its read.
#[tokio::test]
async fn a_pass_reads_the_term_before_it_reads_the_files() {
    let r = rig().await;
    let standby = driver_of(&r.control, &r.lease, "driver-b").await;
    let b = Arc::new(Service::new(Arc::new(standby), Gated::of(&["notes"])));
    b.source.hold_next();
    let passing = {
        let b = b.clone();
        tokio::spawn(async move { b.tick().await })
    };
    b.source.held().await;
    r.driver.leadership().give_back().await.unwrap();
    b.leadership().renew().await.unwrap();
    assert!(b.leadership().acting());
    b.source.release();
    let tick = passing.await.unwrap().unwrap();
    assert!(!tick.leading, "{tick:?}");
    assert!(!b.driver().files_of_term());
    let notes = b.agent(&Name::new("notes").unwrap()).unwrap();
    let c = tenir_record::agent::Caller::parse("support/nightly-triage").unwrap();
    r.fake.forget_calls();
    let early = b
        .driver()
        .open_session(&notes, &session(&c, "new").ask())
        .await;
    assert!(
        matches!(
            &early,
            Err(crate::ask::OpenError::Later(Error::FilesNotRead { .. }))
        ),
        "{early:?}"
    );
    assert_eq!(r.fake.count("CreateActor"), 0);
    assert_eq!(r.fake.count("CreateActorTemplate"), 0);
}

/// A lease that lapses and comes back to the same replica starts a pass at
/// once, as a handover does: the new term's files are read without
/// waiting for the time between passes. Fails when only a handover wakes
/// the loop.
#[tokio::test]
async fn a_lease_that_lapses_and_comes_back_starts_a_pass_at_once() {
    let r = rig().await;
    // A replica of its own, on a lease that lasts 3 s, acted on for 2.
    let timing = Timing {
        duration: Duration::from_secs(3),
        renew_every: Duration::from_secs(1),
        attempt: Duration::from_millis(500),
        margin: Duration::from_secs(1),
        look_every: Duration::from_millis(100),
        serve_lead: Duration::from_millis(100),
    };
    let lease = Memory::new();
    let leadership = Arc::new(Leadership::new(
        lease.holder("driver-c", timing.duration),
        timing,
    ));
    let driver = Driver::new(r.control.clone(), &Name::new("growth").unwrap(), leadership);
    let c = Arc::new(service(driver, Fixed::of(&["notes"])));
    let (passes, stop, running) = run_kept(c.clone(), Duration::from_secs(600));
    assert!(came(&passes, Duration::from_secs(5), |p| *p == Ok(true)).await);
    let first = c.leadership().term();
    lease.break_api(true);
    let lapsed = Instant::now() + Duration::from_secs(5);
    while c.leadership().acting() && Instant::now() < lapsed {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!c.leadership().acting());
    lease.break_api(false);
    let led = || {
        passes
            .lock()
            .unwrap()
            .iter()
            .filter(|p| **p == Ok(true))
            .count()
    };
    let back = Instant::now() + Duration::from_secs(5);
    while led() < 2 && Instant::now() < back {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(led() >= 2, "{:?}", passes.lock().unwrap());
    assert!(c.leadership().term() > first);
    assert!(c.driver().files_of_term());
    stop.send(()).unwrap();
    running.await.unwrap();
}

/// The wait before a pass is tried again, while the files held were not
/// read in the present term, doubles from [`PASS_RETRY`] up to the time
/// between passes, and starts again from [`PASS_RETRY`] in a new term.
/// Fails when a read that keeps failing is retried at the same pace for
/// ever.
#[test]
fn the_retry_of_a_failed_read_backs_off_and_starts_again_in_a_new_term() {
    let every = Duration::from_secs(30);
    let mut backoff = Backoff::new();
    let waits: Vec<u64> = (0..6).map(|_| backoff.wait(1, every).as_secs()).collect();
    assert_eq!(waits, [2, 4, 8, 16, 30, 30]);
    assert_eq!(backoff.wait(2, every), PASS_RETRY);
    assert_eq!(backoff.wait(2, every), PASS_RETRY * 2);
    // Never more than the time between passes, however short.
    let mut short = Backoff::new();
    assert_eq!(
        short.wait(1, Duration::from_secs(1)),
        Duration::from_secs(1)
    );
}

/// A pass whose read began in one term does no work on its agents in the
/// next: its lease lapsed and came back while it read, and it stops before
/// its first agent, as for a lease lost. Fails when the pass checks only
/// that it acts, and goes on with the agents' reach and versions.
#[tokio::test]
async fn a_pass_does_no_work_on_agents_in_a_term_its_read_did_not_begin_in() {
    let r = rig().await;
    let fake = r.fake.clone();
    let a = Arc::new(Service::new(Arc::new(r.driver), Gated::of(&["notes"])));
    assert!(a.tick().await.unwrap().leading);
    a.source.hold_next();
    let passing = {
        let a = a.clone();
        tokio::spawn(async move { a.tick().await })
    };
    a.source.held().await;
    a.leadership().give_back().await.unwrap();
    a.leadership().renew().await.unwrap();
    fake.forget_calls();
    a.source.release();
    let tick = passing.await.unwrap().unwrap();
    assert!(!tick.leading);
    assert!(tick.agents.is_empty(), "{:?}", tick.agents);
    assert_eq!(fake.count("GetActorTemplate"), 0);
}
