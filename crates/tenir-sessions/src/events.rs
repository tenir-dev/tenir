// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The Kubernetes Events a team's session driver writes: the keeping counts
//! crashes, refusals and saves from them. They go in the driver's own
//! namespace, on the agent's ConfigMap, or on the driver's Lease for what is
//! about the lease.
//!
//! | Reason | Type | Object | When |
//! | --- | --- | --- | --- |
//! | `TemplateCreated` | Normal | the agent's ConfigMap | a pass created a version's template |
//! | `VersionUnusable` | Warning | the agent's ConfigMap | a pass found a version it cannot use, and why |
//! | `FileNotTaken` | Warning | the ConfigMap not taken | a pass could not take a ConfigMap's file (unreadable, or another names the agent); repeated while it lasts, so a stale last file is reminded |
//! | `SessionRefused` | Warning | the agent's ConfigMap | a new session was refused because the agent has `sessions.max` |
//! | `Saved` | Normal | the agent's ConfigMap | a synchronous suspend put a session's files in storage: one series for the agent, and for a scenario's suspend one series for each session, written at once the first time in a window, up to 16 open at once for the agent, then counted in the agent's shared series; a second suspend of one session inside a window is counted and written at the window's end |
//! | `Crashed` | Warning | the agent's ConfigMap | a suspend found the session crashed, with Substrate's message |
//! | `Reverted` | Warning | the agent's ConfigMap | a session was reverted to its last durable save, with why: Substrate's crash message, or that its process answered nothing; one series for each session and cause, up to 16 open at once, then one series for the rest |
//! | `SessionRemoved` | Normal | the agent's ConfigMap | a session was deleted (an idle candidate, a half-made one, one of a retiring agent) |
//! | `Moved` | Normal | the agent's ConfigMap | a suspended session was pointed at the template of the version marked "move everyone"; one series for each pair of versions |
//! | `NotMoved` | Warning | the agent's ConfigMap | a session cannot move to the version marked "move everyone", since the two keep other directories: recorded once for each session and version, in a series of its own for the first 16 sessions open at once, and past them counted in one series for the agent, with the latest words |
//! | `MoveFailed` | Warning | the agent's ConfigMap | a move failed: the session stays suspended on its version, and a later look tries again |
//! | `TemplateDeleted` | Normal | the agent's ConfigMap; the driver's Lease for an agent that no ConfigMap names any more | a template the agent's file no longer names, and no session is on, was deleted, or one of a retiring agent; or a template that the driver saw in the file of an agent that no ConfigMap names any more (a trial's draft version, an agent whose file was taken away), once two passes in a row find no session on it: one series for each template |
//! | `TemplateKept` | Warning | the agent's ConfigMap; the driver's Lease for an agent that no ConfigMap names any more | Agent Substrate refused the delete of such a template, with its message: kept, and a later pass looks again |
//! | `Retired` | Normal | the agent's ConfigMap | a retiring agent has no session and no template left, as lists under the agent's lock read it: its ConfigMap may go. Said once in each term of the lease in which a replica finds that, so once more after a change of leader |
//! | `RetireWaits` | Warning | the agent's ConfigMap | a retiring agent is not retired yet because Agent Substrate has kept some of its sessions deleting for five minutes or more: which ones, at most once every half minute |
//! | `LeaseTaken` | Normal | the Lease | this replica began to act, taking a free lease or one another replica no longer held |
//! | `LeaseLost` | Warning | the Lease | this replica acts again after its own lease lapsed |
//!
//! **Bounded, as Kubernetes' own recorder is.** Each reason on each object
//! is one series: its first record writes an Event, and the records that
//! follow within [`WINDOW`] are counted in memory and written as one patch
//! of that Event's `count`, `lastTimestamp` and `message` once the window
//! has passed (at the next record, or at the next pass's
//! [`Events::flush`]). So an agent with many sessions costs at most one
//! write a reason, an object and a window, whatever it does. The message is
//! the latest record's. A record may name a subject in its series
//! ([`Events::record_of`]): a `Reverted` Event is one series for each
//! session and cause (`<actor> for a crash`, `<actor> for a dead
//! process`), so two reverts of two sessions, or of one session for two
//! causes, are two Events with their own words, and a session that
//! crash-loops is still one write a window. **At most [`SUBJECTS_MAX`]
//! series with a subject are open for each object and reason**: a record
//! with a new subject past that is counted in the object and reason's
//! series with no subject, so its count and its latest words are still
//! written, in one more series. So every session of an agent crashing
//! together, or a caller who opens a new session for each crash, costs at
//! most [`SUBJECTS_MAX`] + 1 writes a window for each object and reason,
//! and holds as many series in memory. A series with a subject is forgotten
//! once it is written and quiet for two windows, which frees its place; one
//! whose write keeps failing keeps its place, and is bounded by the same
//! cap.
//!
//! **Never in the way.** A record writes nothing itself: the write runs on a
//! task of its own, and one that fails is counted ([`Events::failed`]) and
//! tried again at the next window. It never fails, nor delays, the operation
//! it describes.
//!
//! **Only the leader writes.** A record made while this replica does not
//! act is dropped. So a replica that loses its lease for good writes no
//! Event of it: the next leader's `LeaseTaken` names it.
//!
//! The Role this needs: `events`, in the core API group, `create` and
//! `patch`, in the driver's own namespace.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use k8s_openapi::api::core::v1::{Event, EventSource, ObjectReference};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{ObjectMeta, Time};
use tenir_cluster::Writer;
pub use tenir_cluster::events::Patched;
use tokio::time::Instant;

use crate::Error;

/// How long the records of one reason on one object are counted before
/// they are written again.
pub const WINDOW: Duration = Duration::from_secs(60);

/// The component an Event names as its source.
pub const COMPONENT: &str = "tenir-session-driver";

/// The most characters of an Event's message.
const MESSAGE_MAX: usize = 1024;

/// The most series with a subject open at once for each object and reason;
/// past it, a record with a new subject goes in the series with none.
pub const SUBJECTS_MAX: usize = 16;

/// Why an Event is written: see the module's table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reason {
    TemplateCreated,
    VersionUnusable,
    FileNotTaken,
    SessionRefused,
    Saved,
    Crashed,
    Reverted,
    SessionRemoved,
    Moved,
    NotMoved,
    MoveFailed,
    TemplateDeleted,
    TemplateKept,
    Retired,
    RetireWaits,
    LeaseTaken,
    LeaseLost,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::TemplateCreated => "TemplateCreated",
            Reason::VersionUnusable => "VersionUnusable",
            Reason::FileNotTaken => "FileNotTaken",
            Reason::SessionRefused => "SessionRefused",
            Reason::Saved => "Saved",
            Reason::Crashed => "Crashed",
            Reason::Reverted => "Reverted",
            Reason::SessionRemoved => "SessionRemoved",
            Reason::Moved => "Moved",
            Reason::NotMoved => "NotMoved",
            Reason::MoveFailed => "MoveFailed",
            Reason::TemplateDeleted => "TemplateDeleted",
            Reason::TemplateKept => "TemplateKept",
            Reason::Retired => "Retired",
            Reason::RetireWaits => "RetireWaits",
            Reason::LeaseTaken => "LeaseTaken",
            Reason::LeaseLost => "LeaseLost",
        }
    }

    /// `Warning` or `Normal`, as Kubernetes types an Event.
    pub fn kind(self) -> &'static str {
        match self {
            Reason::VersionUnusable
            | Reason::FileNotTaken
            | Reason::SessionRefused
            | Reason::Crashed
            | Reason::Reverted
            | Reason::NotMoved
            | Reason::MoveFailed
            | Reason::TemplateKept
            | Reason::RetireWaits
            | Reason::LeaseLost => "Warning",
            Reason::TemplateCreated
            | Reason::Saved
            | Reason::SessionRemoved
            | Reason::Moved
            | Reason::TemplateDeleted
            | Reason::Retired
            | Reason::LeaseTaken => "Normal",
        }
    }
}

/// What an Event is about, in the driver's namespace.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Object {
    ConfigMap(String),
    Lease(String),
}

impl Object {
    fn reference(&self, namespace: &str) -> ObjectReference {
        let (api_version, kind, name) = match self {
            Object::ConfigMap(name) => ("v1", "ConfigMap", name),
            Object::Lease(name) => ("coordination.k8s.io/v1", "Lease", name),
        };
        ObjectReference {
            api_version: Some(api_version.into()),
            kind: Some(kind.into()),
            name: Some(name.clone()),
            namespace: Some(namespace.into()),
            ..ObjectReference::default()
        }
    }

    fn name(&self) -> &str {
        match self {
            Object::ConfigMap(name) | Object::Lease(name) => name,
        }
    }
}

type Boxed<'a, T> = Pin<Box<dyn Future<Output = Result<T, Error>> + Send + 'a>>;

/// Where Events go: the API server ([`KubeEvents`]), or a test's memory.
pub trait Sink: Send + Sync {
    fn create(&self, event: Event) -> Boxed<'_, ()>;
    /// Sets a written Event's count, last time and message.
    fn patch(&self, name: String, count: i32, last: Time, message: String) -> Boxed<'_, Patched>;
}

/// The API server, through the driver's writer, in its own namespace.
pub struct KubeEvents {
    writer: Writer,
    namespace: String,
}

impl KubeEvents {
    pub fn new(writer: Writer, namespace: &str) -> Self {
        Self {
            writer,
            namespace: namespace.to_owned(),
        }
    }
}

impl Sink for KubeEvents {
    fn create(&self, event: Event) -> Boxed<'_, ()> {
        Box::pin(async move { Ok(self.writer.create_event(&self.namespace, &event).await?) })
    }

    fn patch(&self, name: String, count: i32, last: Time, message: String) -> Boxed<'_, Patched> {
        Box::pin(async move {
            Ok(self
                .writer
                .patch_event(&self.namespace, &name, count, last, &message)
                .await?)
        })
    }
}

/// One reason on one object: what is written, and what is counted since.
struct Series {
    /// The Event's name, once it is written.
    name: Option<String>,
    count: i32,
    /// The count the Event holds.
    written: i32,
    first: SystemTime,
    last: SystemTime,
    message: String,
    /// When the last write was sent.
    sent: Option<Instant>,
    writing: bool,
}

/// A series: its object, its reason, and its subject (empty for none).
type Key = (Object, Reason, String);

#[derive(Default)]
struct State {
    series: BTreeMap<Key, Series>,
    /// Each agent's ConfigMap, as the last pass served it.
    config_maps: BTreeMap<String, String>,
}

impl State {
    /// How many series with a subject `object` and `reason` hold.
    fn subjects(&self, object: &Object, reason: Reason) -> usize {
        let from = (object.clone(), reason, String::new());
        self.series
            .range(from..)
            .take_while(|((o, r, _), _)| o == object && *r == reason)
            .filter(|((_, _, subject), _)| !subject.is_empty())
            .count()
    }
}

struct Inner {
    sink: Arc<dyn Sink>,
    namespace: String,
    instance: String,
    lease: String,
    window: Duration,
    acting: Box<dyn Fn() -> bool + Send + Sync>,
    state: Mutex<State>,
    in_flight: tokio::sync::watch::Sender<usize>,
    failed: AtomicU64,
    names: AtomicU64,
}

/// The driver's Events. Clones share their series.
#[derive(Clone)]
pub struct Events(Arc<Inner>);

impl Events {
    /// The Events of the replica `instance` (its pod's name), in
    /// `namespace`, whose lease is named `lease`. `acting` says whether
    /// this replica acts now: only then is a record written.
    pub fn new(
        sink: Arc<dyn Sink>,
        namespace: &str,
        instance: &str,
        lease: &str,
        acting: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Self {
        Self(Arc::new(Inner {
            sink,
            namespace: namespace.to_owned(),
            instance: instance.to_owned(),
            lease: lease.to_owned(),
            window: WINDOW,
            acting: Box::new(acting),
            state: Mutex::new(State::default()),
            in_flight: tokio::sync::watch::channel(0).0,
            failed: AtomicU64::new(0),
            names: AtomicU64::new(0),
        }))
    }

    /// The same, with another window than [`WINDOW`], for the tests.
    #[cfg(test)]
    pub(crate) fn with_window(self, window: Duration) -> Self {
        let inner = Arc::try_unwrap(self.0).unwrap_or_else(|_| panic!("not shared yet"));
        Self(Arc::new(Inner { window, ..inner }))
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The object of an Event about `agent`: its ConfigMap as the last pass
    /// served it, else the ConfigMap named as the agent, as the renderer
    /// names it.
    pub fn agent(&self, agent: &str) -> Object {
        Object::ConfigMap(
            self.state()
                .config_maps
                .get(agent)
                .cloned()
                .unwrap_or_else(|| agent.to_owned()),
        )
    }

    /// The driver's Lease, for the Events about it.
    pub fn lease(&self) -> Object {
        Object::Lease(self.0.lease.clone())
    }

    /// Each agent's ConfigMap, as a pass served them.
    pub fn set_config_maps(&self, served: impl IntoIterator<Item = (String, String)>) {
        self.state().config_maps = served.into_iter().collect();
    }

    /// Records `reason` on `object` with `message`: written now when its
    /// series has not been written within the window, else counted. Dropped
    /// when this replica does not act.
    pub fn record(&self, object: Object, reason: Reason, message: impl Into<String>) {
        self.record_of(object, reason, "", message);
    }

    /// Records `reason` on `object` with `message` in the series of
    /// `subject` (a session and a cause): its own Event, as [`Events::record`]
    /// writes one series.
    pub fn record_of(
        &self,
        object: Object,
        reason: Reason,
        subject: &str,
        message: impl Into<String>,
    ) {
        if !(self.0.acting)() {
            return;
        }
        let now = SystemTime::now();
        let mut message: String = message.into();
        if message.len() > MESSAGE_MAX {
            let mut end = MESSAGE_MAX;
            while !message.is_char_boundary(end) {
                end -= 1;
            }
            message.truncate(end);
        }
        let mut state = self.state();
        let mut key = (object, reason, subject.to_owned());
        if !subject.is_empty()
            && !state.series.contains_key(&key)
            && state.subjects(&key.0, reason) >= SUBJECTS_MAX
        {
            key.2 = String::new();
        }
        let series = state.series.entry(key.clone()).or_insert(Series {
            name: None,
            count: 0,
            written: 0,
            first: now,
            last: now,
            message: String::new(),
            sent: None,
            writing: false,
        });
        series.count = series.count.saturating_add(1);
        series.last = now;
        series.message = message;
        if self.due(series) {
            self.write(&key, series);
        }
    }

    /// Writes every series that has counted records since its last write and
    /// whose window has passed. Each pass calls it, so a count is written
    /// within a window and a pass of the last record.
    pub fn flush(&self) {
        if !(self.0.acting)() {
            return;
        }
        let mut state = self.state();
        let window = self.0.window;
        state.series.retain(|(_, _, subject), series| {
            subject.is_empty()
                || series.writing
                || series.count > series.written
                || series.sent.is_none_or(|t| t.elapsed() < window * 2)
        });
        let keys: Vec<Key> = state.series.keys().cloned().collect();
        for key in keys {
            if let Some(series) = state.series.get_mut(&key)
                && self.due(series)
            {
                self.write(&key, series);
            }
        }
    }

    /// How many writes failed. Each is tried again at its next window.
    pub fn failed(&self) -> u64 {
        self.0.failed.load(Ordering::SeqCst)
    }

    /// Ends when no write is in flight.
    pub async fn settled(&self) {
        let mut in_flight = self.0.in_flight.subscribe();
        let _ = in_flight.wait_for(|n| *n == 0).await;
    }

    fn due(&self, series: &Series) -> bool {
        !series.writing
            && series.count > series.written
            && series.sent.is_none_or(|t| t.elapsed() >= self.0.window)
    }

    /// Sends one write of `series` on a task of its own.
    fn write(&self, key: &Key, series: &mut Series) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        series.writing = true;
        series.sent = Some(Instant::now());
        let (object, reason, subject) = key.clone();
        let name = series.name.clone();
        let count = series.count;
        let first = series.first;
        let last = series.last;
        let message = series.message.clone();
        let inner = self.0.clone();
        let events = self.clone();
        inner.in_flight.send_modify(|n| *n += 1);
        runtime.spawn(async move {
            let written = match name {
                Some(name) => {
                    match inner
                        .sink
                        .patch(name.clone(), count, time(last), message.clone())
                        .await
                    {
                        Ok(Patched::Done) => Ok(name),
                        Ok(Patched::Gone) => {
                            events
                                .create(&object, reason, count, first, last, &message)
                                .await
                        }
                        Err(e) => Err(e),
                    }
                }
                None => {
                    events
                        .create(&object, reason, count, first, last, &message)
                        .await
                }
            };
            {
                let mut state = events.state();
                if let Some(series) = state.series.get_mut(&(object, reason, subject)) {
                    series.writing = false;
                    match written {
                        Ok(name) => {
                            series.name = Some(name);
                            series.written = count;
                        }
                        Err(_) => {
                            inner.failed.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                }
            }
            inner.in_flight.send_modify(|n| *n -= 1);
        });
    }

    /// Creates a new Event for a series, and returns its name.
    async fn create(
        &self,
        object: &Object,
        reason: Reason,
        count: i32,
        first: SystemTime,
        last: SystemTime,
        message: &str,
    ) -> Result<String, Error> {
        let inner = &self.0;
        let base: String = object.name().chars().take(200).collect();
        let n = inner.names.fetch_add(1, Ordering::SeqCst);
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let name = format!("{base}.{:x}", (nanos as u64) ^ n.rotate_left(48));
        let event = Event {
            metadata: ObjectMeta {
                name: Some(name.clone()),
                namespace: Some(inner.namespace.clone()),
                ..ObjectMeta::default()
            },
            involved_object: object.reference(&inner.namespace),
            reason: Some(reason.as_str().into()),
            message: Some(message.to_owned()),
            type_: Some(reason.kind().into()),
            count: Some(count),
            first_timestamp: Some(time(first)),
            last_timestamp: Some(time(last)),
            source: Some(EventSource {
                component: Some(COMPONENT.into()),
                host: None,
            }),
            reporting_component: Some(format!("tenir.dev/{COMPONENT}")),
            reporting_instance: Some(inner.instance.clone()),
            ..Event::default()
        };
        inner.sink.create(event).await?;
        Ok(name)
    }
}

fn time(at: SystemTime) -> Time {
    Time(
        k8s_openapi::jiff::Timestamp::try_from(at)
            .unwrap_or(k8s_openapi::jiff::Timestamp::UNIX_EPOCH),
    )
}

/// Events kept in memory, for the tests of this crate.
#[cfg(test)]
pub(crate) mod memory {
    use std::sync::atomic::AtomicBool;

    use super::*;

    /// What was written: every create, and every patch.
    #[derive(Default)]
    pub(crate) struct Written {
        pub creates: Mutex<Vec<Event>>,
        pub patches: Mutex<Vec<(String, i32, String)>>,
        /// While set, every write fails.
        pub broken: AtomicBool,
        /// While set, every patch finds the Event gone.
        pub gone: AtomicBool,
    }

    impl Written {
        pub(crate) fn creates(&self) -> Vec<Event> {
            self.creates.lock().unwrap().clone()
        }

        pub(crate) fn patches(&self) -> Vec<(String, i32, String)> {
            self.patches.lock().unwrap().clone()
        }

        /// Each Event's reason, in the order they were created.
        pub(crate) fn reasons(&self) -> Vec<String> {
            self.creates()
                .iter()
                .map(|e| e.reason.clone().unwrap_or_default())
                .collect()
        }

        fn check(&self) -> Result<(), Error> {
            if self.broken.load(Ordering::SeqCst) {
                Err(Error::Invalid("the API server answered 500".into()))
            } else {
                Ok(())
            }
        }
    }

    impl Sink for Written {
        fn create(&self, event: Event) -> Boxed<'_, ()> {
            Box::pin(async move {
                self.check()?;
                self.creates.lock().unwrap().push(event);
                Ok(())
            })
        }

        fn patch(
            &self,
            name: String,
            count: i32,
            _last: Time,
            message: String,
        ) -> Boxed<'_, Patched> {
            Box::pin(async move {
                self.check()?;
                if self.gone.load(Ordering::SeqCst) {
                    return Ok(Patched::Gone);
                }
                self.patches.lock().unwrap().push((name, count, message));
                Ok(Patched::Done)
            })
        }
    }
}

#[cfg(test)]
mod tests;
