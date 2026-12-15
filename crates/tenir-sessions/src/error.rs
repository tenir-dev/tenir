// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

use tenir_substrate::ControlError;

use crate::driver::Unusable;

/// What stops the driver from doing what it was asked.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Substrate's own answer, with the call that got it.
    #[error(transparent)]
    Substrate(ControlError),
    #[error(transparent)]
    Cluster(#[from] tenir_cluster::Error),
    /// This replica does not hold the lease, so it does not act.
    #[error("this session driver does not hold the lease{}", held_by(.holder))]
    NotLeader { holder: Option<String> },
    /// This replica acts, and no pass whose read of the agents' files began
    /// in its present term has served them yet: it makes no session and
    /// moves none until one has.
    #[error(
        "this session driver acts from term {term}, and has not read the agents' files in that term yet"
    )]
    FilesNotRead { term: u64 },
    /// No ConfigMap names the agent in the files a pass served last: the
    /// driver makes no session of it and moves none.
    #[error("{agent} is not served: no ConfigMap names it now")]
    NotServed { agent: String },
    /// The request took a file of the agent that the driver has been
    /// served anew since, and the new one no longer holds the version the
    /// request would use: it makes nothing, and the next request takes the
    /// present file.
    #[error("{agent}'s file changed since this request read it")]
    FileChanged { agent: String },
    /// An agent's name leaves no room for what an actor's name adds to it.
    #[error(
        "{agent:?} is too long for a session driver's names: at most {max} characters, because every session's name adds -- and a hash to it"
    )]
    NameTooLong { agent: String, max: usize },
    /// A session name or tenant that the door would not pass on.
    #[error(
        "{0:?} is not a name for a session or tenant: 1 to 64 letters, digits, '.', '_' or '-'"
    )]
    BadSubject(String),
    #[error("{agent}'s settings do not hold the version {version}")]
    UnknownVersion { agent: String, version: String },
    /// The actor is not one of this agent's sessions.
    #[error("actor {actor} is not a session of {agent}")]
    NotASession { agent: String, actor: String },
    /// The actor is not a candidate session of this agent.
    #[error("actor {actor} is not a candidate session of {agent}")]
    NotACandidate { agent: String, actor: String },
    /// A session in a state that no revert takes.
    #[error(
        "session {actor} is {state}, and a revert takes a crashed, running or suspended session"
    )]
    CannotRevert { actor: String, state: String },
    /// A session moves only while it is suspended.
    #[error("session {actor} is {state}: it moves to another version only while it is suspended")]
    NotSuspended { actor: String, state: String },
    /// Substrate repoints an actor only at a template with the same volumes
    /// and the same volume mounts.
    #[error(
        "session {actor} cannot move to {template}: its volumes or volume mounts differ from the ones it has, and a session moves only between versions that keep the same files"
    )]
    OtherFiles { actor: String, template: String },
    /// The version cannot be used: the driver creates nothing for it and
    /// opens no new session on it. Its sessions that exist go on.
    #[error("{agent} version {version} cannot be used: {why}")]
    VersionUnusable {
        agent: String,
        version: String,
        why: Unusable,
    },
    /// The agent's file carries the retire mark: no new session is opened.
    #[error("{agent} is retiring: it opens no new session")]
    Retiring { agent: String },
    /// The agent already has as many sessions as its settings allow.
    #[error("{agent} has {max} sessions, which is as many as its settings allow")]
    SessionsFull { agent: String, max: u32 },
    /// Substrate is deleting the session's actor: a request for it waits
    /// until it is gone, and then opens a new one.
    #[error("session {actor} is being deleted")]
    Deleting { actor: String },
    /// What the driver was asked cannot be made into Substrate's objects.
    #[error("{0}")]
    Invalid(String),
}

impl From<ControlError> for Error {
    /// A write that the lease stopped ([`ControlError::Lapsed`]) is this
    /// replica no longer holding the lease, as a refused check is: a caller
    /// tries again later, at the replica that holds it.
    fn from(e: ControlError) -> Self {
        match e {
            ControlError::Lapsed { .. } => Error::NotLeader { holder: None },
            e => Error::Substrate(e),
        }
    }
}

fn held_by(holder: &Option<String>) -> String {
    match holder {
        Some(h) => format!(": {h} does"),
        None => String::new(),
    }
}
