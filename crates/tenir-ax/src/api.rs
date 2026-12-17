// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Tenir's view of AX: what it creates, what it reads back, and AX's errors
//! in Tenir's words.

use std::future::Future;

/// A gateway: what a task may reach outside the cluster.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gateway {
    pub atespace: String,
    pub name: String,
    /// The HTTPS hosts a task may call, on port 443.
    pub https_hosts: Vec<String>,
    /// Hosts whose requests get a credential in a header, outside the
    /// sandbox. A task may call these too.
    pub injected: Vec<Injection>,
}

/// A credential that the egress gateway puts into one header of the
/// requests to one host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Injection {
    pub host: String,
    pub header: String,
    pub prefix: String,
    pub credential: Credential,
}

/// What the egress gateway puts into the header: Agent Substrate's
/// `CredentialHeader` holds exactly one of the two.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Credential {
    /// A secret, as the credential provider resolves it, such as
    /// `ate-secret://k8s.io/default/<namespace>/<secret>/<key>`.
    Uri(String),
    /// A token that Agent Substrate mints for the actor that sends the
    /// request, for `audiences`, lasting `expiration_seconds`: how a task's
    /// run proves who it is to the agents it calls.
    ActorToken {
        audiences: Vec<String>,
        expiration_seconds: i64,
    },
}

/// A workspace: what a task starts with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    pub atespace: String,
    pub name: String,
    /// Git repositories cloned into it.
    pub repositories: Vec<Repository>,
    /// Files it starts with, by path under the workspace and content.
    pub files: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repository {
    /// The HTTPS URL.
    pub url: String,
    /// The branch, tag or commit; empty for AX's default, `main`.
    pub reference: String,
    /// Where it goes in the workspace; empty for the repository's base name.
    pub dir: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    pub atespace: String,
    pub name: String,
    /// The image, pinned by digest. Empty for AX's default task image.
    pub image: String,
    /// The command. A task runs only the command it names.
    pub commands: Vec<String>,
    pub env: Vec<(String, String)>,
    pub workspace: Option<String>,
    pub gateway: Option<String>,
    /// Lets the router's allowed identities run commands in it.
    pub debug: bool,
    /// What the agent is asked to achieve, in its own words.
    pub goal: Option<String>,
    pub cpu: Option<String>,
    pub memory: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TaskRef {
    pub atespace: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskState {
    /// Created and not yet resumed.
    Suspended,
    Queued,
    Working,
    RequiresAction,
    Succeeded {
        exit_code: i32,
        output: String,
    },
    Failed {
        exit_code: i32,
        detail: String,
    },
    Cancelled,
    /// A state this release does not know, by AX's name.
    Other(String),
}

impl TaskState {
    /// Whether the task will not change state again on its own.
    pub fn is_final(&self) -> bool {
        matches!(
            self,
            TaskState::Succeeded { .. } | TaskState::Failed { .. } | TaskState::Cancelled
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskStatus {
    pub state: TaskState,
    /// Agent Substrate's actor that runs the task, and its uid.
    pub actor: String,
    pub actor_uid: String,
    /// The actor's template, which names the task's lines in its worker's log.
    pub template: String,
    pub attempt: i32,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0} not found")]
    NotFound(String),
    #[error("{0} exists already")]
    Exists(String),
    #[error("AX cannot be reached: {0}")]
    Unavailable(String),
    #[error("AX refused it: {0}")]
    Invalid(String),
    #[error("AX failed: {0}")]
    Other(String),
}

impl Error {
    pub(crate) fn from_status(what: &str, status: &tonic::Status) -> Self {
        let message = status.message().to_owned();
        match status.code() {
            tonic::Code::NotFound => Error::NotFound(what.to_owned()),
            tonic::Code::AlreadyExists => Error::Exists(what.to_owned()),
            tonic::Code::Unavailable | tonic::Code::DeadlineExceeded => Error::Unavailable(message),
            tonic::Code::InvalidArgument | tonic::Code::FailedPrecondition => {
                Error::Invalid(message)
            }
            code => Error::Other(format!("{code:?}: {message}")),
        }
    }
}

pub trait AxApi {
    /// Creates the gateway, or brings its egress to what is asked.
    fn ensure_gateway(&self, gateway: &Gateway) -> impl Future<Output = Result<(), Error>> + Send;
    /// The gateway as AX holds it, or `None` when it does not exist.
    fn gateway(
        &self,
        atespace: &str,
        name: &str,
    ) -> impl Future<Output = Result<Option<Gateway>, Error>> + Send;
    /// The names of the gateways in an atespace.
    fn list_gateways(
        &self,
        atespace: &str,
    ) -> impl Future<Output = Result<Vec<String>, Error>> + Send;
    /// The names of the workspaces in an atespace.
    fn list_workspaces(
        &self,
        atespace: &str,
    ) -> impl Future<Output = Result<Vec<String>, Error>> + Send;
    /// Creates the workspace unless it exists. A workspace cannot change in
    /// place, so a changed one comes under a new name.
    fn ensure_workspace(
        &self,
        workspace: &Workspace,
    ) -> impl Future<Output = Result<(), Error>> + Send;
    /// Creates the task, suspended.
    fn create_task(&self, task: &Task) -> impl Future<Output = Result<TaskRef, Error>> + Send;
    fn resume_task(&self, task: &TaskRef) -> impl Future<Output = Result<(), Error>> + Send;
    fn task(&self, task: &TaskRef) -> impl Future<Output = Result<TaskStatus, Error>> + Send;
    /// The names of the tasks in an atespace.
    fn list_tasks(&self, atespace: &str)
    -> impl Future<Output = Result<Vec<String>, Error>> + Send;
    fn delete_task(&self, task: &TaskRef) -> impl Future<Output = Result<(), Error>> + Send;
    fn delete_workspace(
        &self,
        atespace: &str,
        name: &str,
    ) -> impl Future<Output = Result<(), Error>> + Send;
    fn delete_gateway(
        &self,
        atespace: &str,
        name: &str,
    ) -> impl Future<Output = Result<(), Error>> + Send;
}
