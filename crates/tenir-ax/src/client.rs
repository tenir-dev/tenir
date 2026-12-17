// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The adapter over AX's generated gRPC client.

use std::time::Duration;

use tonic::transport::Channel;

use crate::api::{
    AxApi, Credential, Error, Gateway, Injection, Task, TaskRef, TaskState, TaskStatus, Workspace,
};
use crate::pb::ax::v1alpha1 as ax;
use crate::pb::ax::v1alpha1::ax_client::AxClient;
use crate::pb::substrate::ateapi::v1 as ate;

const API_VERSION: &str = "ax.io/v1alpha1";

/// How long reaching AX may take.
pub const CONNECT_LIMIT: Duration = Duration::from_secs(10);
/// How long one call to AX may take: a server that never answers ends in
/// an error, not a keeper that waits for ever.
pub const CALL_LIMIT: Duration = Duration::from_secs(60);

/// AX's server, reached without a credential, as `http://ax-server.ax-system.svc:8080`.
#[derive(Clone)]
pub struct Ax {
    client: AxClient<Channel>,
}

impl Ax {
    pub async fn connect(endpoint: &str) -> Result<Self, Error> {
        Self::connect_within(endpoint, CONNECT_LIMIT, CALL_LIMIT).await
    }

    /// Reaches AX within `connect`, each call then having `call`.
    pub async fn connect_within(
        endpoint: &str,
        connect: Duration,
        call: Duration,
    ) -> Result<Self, Error> {
        let to = Channel::from_shared(endpoint.to_owned())
            .map_err(|e| Error::Invalid(format!("{endpoint}: {e}")))?
            .connect_timeout(connect)
            .timeout(call);
        let channel = tokio::time::timeout(connect, to.connect())
            .await
            .map_err(|_| {
                Error::Unavailable(format!(
                    "{endpoint}: no answer within {}s",
                    connect.as_secs()
                ))
            })?
            .map_err(|e| Error::Unavailable(format!("{endpoint}: {e}")))?;
        Ok(Self {
            client: AxClient::new(channel),
        })
    }
}

fn meta(atespace: &str, name: &str) -> Option<ax::ObjectMeta> {
    Some(ax::ObjectMeta {
        name: name.to_owned(),
        atespace: atespace.to_owned(),
        ..ax::ObjectMeta::default()
    })
}

/// One rule for each host that gets a credential, then one for the others.
fn egress(gateway: &Gateway) -> Vec<ate::EgressRule> {
    let https = |hostnames: Vec<String>, effects: Option<ate::HttpRuleEffects>| ate::EgressRule {
        https: Some(ate::HttpsRule {
            hostnames,
            effects,
            ..ate::HttpsRule::default()
        }),
        ..ate::EgressRule::default()
    };
    let mut rules: Vec<ate::EgressRule> = gateway
        .injected
        .iter()
        .map(|i| {
            https(
                vec![i.host.clone()],
                Some(ate::HttpRuleEffects {
                    replace_headers: vec![credential_header(i)],
                }),
            )
        })
        .collect();
    if !gateway.https_hosts.is_empty() {
        rules.push(https(gateway.https_hosts.clone(), None));
    }
    rules
}

/// One injection as Agent Substrate's header: a secret's URI, or the
/// source of a token for the calling actor, never both.
fn credential_header(i: &Injection) -> ate::CredentialHeader {
    let mut header = ate::CredentialHeader {
        header: i.header.clone(),
        prefix: i.prefix.clone(),
        ..ate::CredentialHeader::default()
    };
    match &i.credential {
        Credential::Uri(uri) => header.credential_uri = uri.clone(),
        Credential::ActorToken {
            audiences,
            expiration_seconds,
        } => {
            header.actor_jwt = Some(ate::ActorJwtSource {
                audiences: audiences.clone(),
                expiration_seconds: *expiration_seconds,
            });
        }
    }
    header
}

/// What a header of AX's rules puts in: the actor's token when it names a
/// source for one, the secret's URI otherwise.
fn credential_of(header: &ate::CredentialHeader) -> Credential {
    match &header.actor_jwt {
        Some(jwt) => Credential::ActorToken {
            audiences: jwt.audiences.clone(),
            expiration_seconds: jwt.expiration_seconds,
        },
        None => Credential::Uri(header.credential_uri.clone()),
    }
}

/// The gateway's hosts and injected credentials, from AX's rules.
fn gateway_of(atespace: &str, name: &str, spec: Option<&ax::GatewaySpec>) -> Gateway {
    let mut gateway = Gateway {
        atespace: atespace.to_owned(),
        name: name.to_owned(),
        https_hosts: Vec::new(),
        injected: Vec::new(),
    };
    for rule in spec.map(|s| s.egress.as_slice()).unwrap_or_default() {
        let Some(https) = &rule.https else {
            continue;
        };
        let headers = https
            .effects
            .as_ref()
            .map(|e| e.replace_headers.as_slice())
            .unwrap_or_default();
        if headers.is_empty() {
            gateway.https_hosts.extend(https.hostnames.iter().cloned());
            continue;
        }
        for host in &https.hostnames {
            for header in headers {
                gateway.injected.push(Injection {
                    host: host.clone(),
                    header: header.header.clone(),
                    prefix: header.prefix.clone(),
                    credential: credential_of(header),
                });
            }
        }
    }
    gateway
}

fn state(status: &ax::TaskStatus) -> TaskState {
    let outcome = status.outcome.clone().unwrap_or_default();
    match ax::TaskState::try_from(status.state).unwrap_or(ax::TaskState::Unspecified) {
        ax::TaskState::Suspended | ax::TaskState::Suspending | ax::TaskState::Idle => {
            TaskState::Suspended
        }
        ax::TaskState::Queued => TaskState::Queued,
        ax::TaskState::Working => TaskState::Working,
        ax::TaskState::RequiresAction => TaskState::RequiresAction,
        ax::TaskState::Completed => match ax::TaskResult::try_from(outcome.result) {
            Ok(ax::TaskResult::Succeeded) => TaskState::Succeeded {
                exit_code: outcome.exit_code,
                output: outcome.output,
            },
            Ok(ax::TaskResult::Cancelled) => TaskState::Cancelled,
            _ => TaskState::Failed {
                exit_code: outcome.exit_code,
                detail: outcome.status.map(|s| s.message).unwrap_or_default(),
            },
        },
        ax::TaskState::Failed => TaskState::Failed {
            exit_code: outcome.exit_code,
            detail: status
                .status_detail
                .as_ref()
                .map(|d| d.detail.clone())
                .filter(|d| !d.is_empty())
                .or_else(|| outcome.status.map(|s| s.message))
                .unwrap_or_default(),
        },
        ax::TaskState::Cancelled => TaskState::Cancelled,
        ax::TaskState::Unspecified => TaskState::Other(format!("state {}", status.state)),
    }
}

impl AxApi for Ax {
    async fn ensure_gateway(&self, gateway: &Gateway) -> Result<(), Error> {
        let what = format!("gateway {}/{}", gateway.atespace, gateway.name);
        let wanted = ax::Gateway {
            api_version: API_VERSION.into(),
            kind: "Gateway".into(),
            metadata: meta(&gateway.atespace, &gateway.name),
            spec: Some(ax::GatewaySpec {
                egress: egress(gateway),
            }),
        };
        let mut client = self.client.clone();
        let found = client
            .get_gateway(ax::GetGatewayRequest {
                atespace: gateway.atespace.clone(),
                name: gateway.name.clone(),
            })
            .await;
        match found {
            Ok(current) if current.get_ref().spec == wanted.spec => Ok(()),
            Ok(current) => {
                let mut updated = current.into_inner();
                updated.spec = wanted.spec;
                client
                    .update_gateway(ax::UpdateGatewayRequest {
                        gateway: Some(updated),
                    })
                    .await
                    .map(drop)
                    .map_err(|s| Error::from_status(&what, &s))
            }
            Err(status) if status.code() == tonic::Code::NotFound => client
                .create_gateway(ax::CreateGatewayRequest {
                    gateway: Some(wanted),
                })
                .await
                .map(drop)
                .map_err(|s| Error::from_status(&what, &s)),
            Err(status) => Err(Error::from_status(&what, &status)),
        }
    }

    async fn gateway(&self, atespace: &str, name: &str) -> Result<Option<Gateway>, Error> {
        match self
            .client
            .clone()
            .get_gateway(ax::GetGatewayRequest {
                atespace: atespace.to_owned(),
                name: name.to_owned(),
            })
            .await
        {
            Ok(found) => Ok(Some(gateway_of(
                atespace,
                name,
                found.get_ref().spec.as_ref(),
            ))),
            Err(status) if status.code() == tonic::Code::NotFound => Ok(None),
            Err(status) => Err(Error::from_status(
                &format!("gateway {atespace}/{name}"),
                &status,
            )),
        }
    }

    async fn list_gateways(&self, atespace: &str) -> Result<Vec<String>, Error> {
        Ok(self
            .client
            .clone()
            .list_gateways(ax::ListGatewaysRequest {
                atespace: atespace.to_owned(),
            })
            .await
            .map_err(|s| Error::from_status(&format!("gateways in {atespace}"), &s))?
            .into_inner()
            .gateways
            .into_iter()
            .filter_map(|g| g.metadata.map(|m| m.name))
            .collect())
    }

    async fn list_workspaces(&self, atespace: &str) -> Result<Vec<String>, Error> {
        const PAGE: i64 = 100;
        let mut names = Vec::new();
        let mut offset = 0;
        loop {
            let page = self
                .client
                .clone()
                .list_workspaces(ax::ListWorkspacesRequest {
                    atespace: atespace.to_owned(),
                    limit: PAGE,
                    offset,
                })
                .await
                .map_err(|s| Error::from_status(&format!("workspaces in {atespace}"), &s))?
                .into_inner()
                .workspaces;
            let count = i64::try_from(page.len()).unwrap_or(PAGE);
            names.extend(page.into_iter().filter_map(|w| w.metadata.map(|m| m.name)));
            if count < PAGE {
                return Ok(names);
            }
            offset += count;
        }
    }

    async fn ensure_workspace(&self, workspace: &Workspace) -> Result<(), Error> {
        let what = format!("workspace {}/{}", workspace.atespace, workspace.name);
        let mut client = self.client.clone();
        let found = client
            .get_workspace(ax::GetWorkspaceRequest {
                atespace: workspace.atespace.clone(),
                name: workspace.name.clone(),
            })
            .await;
        match found {
            Ok(_) => Ok(()),
            Err(status) if status.code() == tonic::Code::NotFound => {
                let git = workspace
                    .repositories
                    .iter()
                    .map(|r| ax::GitRepo {
                        repo: r.url.clone(),
                        r#ref: r.reference.clone(),
                        dir: r.dir.clone(),
                        ..ax::GitRepo::default()
                    })
                    .collect();
                let wanted = ax::Workspace {
                    api_version: API_VERSION.into(),
                    kind: "Workspace".into(),
                    metadata: meta(&workspace.atespace, &workspace.name),
                    spec: Some(ax::WorkspaceSpec {
                        setup: Some(ax::WorkspaceSetup {
                            git,
                            files: workspace
                                .files
                                .iter()
                                .map(|(path, content)| ax::File {
                                    path: path.clone(),
                                    content: content.clone(),
                                })
                                .collect(),
                            ..ax::WorkspaceSetup::default()
                        }),
                        ..ax::WorkspaceSpec::default()
                    }),
                    ..ax::Workspace::default()
                };
                client
                    .create_workspace(ax::CreateWorkspaceRequest {
                        workspace: Some(wanted),
                    })
                    .await
                    .map(drop)
                    .map_err(|s| Error::from_status(&what, &s))
            }
            Err(status) => Err(Error::from_status(&what, &status)),
        }
    }

    async fn create_task(&self, task: &Task) -> Result<TaskRef, Error> {
        let what = format!("task {}/{}", task.atespace, task.name);
        let limits = (task.cpu.is_some() || task.memory.is_some()).then(|| ax::ResourcesSpec {
            limits: Some(ax::ResourceList {
                cpu: task.cpu.clone().unwrap_or_default(),
                memory: task.memory.clone().unwrap_or_default(),
            }),
        });
        let spec = ax::TaskSpec {
            profile: Some(ax::Profile {
                image: task.image.clone(),
                resources: limits,
                ..ax::Profile::default()
            }),
            commands: task.commands.clone(),
            env: task
                .env
                .iter()
                .map(|(name, value)| ax::EnvVar {
                    name: name.clone(),
                    value: value.clone(),
                })
                .collect(),
            workspace: task.workspace.as_ref().map(|name| ax::WorkspaceRef {
                name: name.clone(),
                ..ax::WorkspaceRef::default()
            }),
            gateway: task
                .gateway
                .as_ref()
                .map(|name| ax::GatewayRef { name: name.clone() }),
            debug: task.debug,
            goal: task
                .goal
                .as_ref()
                .map(|text| ax::Goal { text: text.clone() }),
            ..ax::TaskSpec::default()
        };
        let created = self
            .client
            .clone()
            .create_task(ax::CreateTaskRequest {
                task: Some(ax::Task {
                    api_version: API_VERSION.into(),
                    kind: "Task".into(),
                    metadata: meta(&task.atespace, &task.name),
                    spec: Some(spec),
                    ..ax::Task::default()
                }),
            })
            .await
            .map_err(|s| Error::from_status(&what, &s))?
            .into_inner();
        let metadata = created.metadata.unwrap_or_default();
        Ok(TaskRef {
            atespace: if metadata.atespace.is_empty() {
                task.atespace.clone()
            } else {
                metadata.atespace
            },
            name: if metadata.name.is_empty() {
                task.name.clone()
            } else {
                metadata.name
            },
        })
    }

    async fn resume_task(&self, task: &TaskRef) -> Result<(), Error> {
        self.client
            .clone()
            .resume_task(ax::ResumeTaskRequest {
                atespace: task.atespace.clone(),
                name: task.name.clone(),
            })
            .await
            .map(drop)
            .map_err(|s| Error::from_status(&format!("task {}/{}", task.atespace, task.name), &s))
    }

    async fn task(&self, task: &TaskRef) -> Result<TaskStatus, Error> {
        let found = self
            .client
            .clone()
            .get_task(ax::GetTaskRequest {
                atespace: task.atespace.clone(),
                name: task.name.clone(),
            })
            .await
            .map_err(|s| Error::from_status(&format!("task {}/{}", task.atespace, task.name), &s))?
            .into_inner();
        let status = found.status.unwrap_or_default();
        Ok(TaskStatus {
            state: state(&status),
            actor: status.actor.clone(),
            actor_uid: status.actor_uid.clone(),
            template: status.ate_actor_template.clone(),
            attempt: status.attempt,
        })
    }

    async fn list_tasks(&self, atespace: &str) -> Result<Vec<String>, Error> {
        const PAGE: i64 = 100;
        let mut names = Vec::new();
        let mut offset = 0;
        loop {
            let page = self
                .client
                .clone()
                .list_tasks(ax::ListTasksRequest {
                    atespace: atespace.to_owned(),
                    limit: PAGE,
                    offset,
                })
                .await
                .map_err(|s| Error::from_status(&format!("tasks in {atespace}"), &s))?
                .into_inner()
                .tasks;
            let count = i64::try_from(page.len()).unwrap_or(PAGE);
            names.extend(page.into_iter().filter_map(|t| t.metadata.map(|m| m.name)));
            if count < PAGE {
                return Ok(names);
            }
            offset += count;
        }
    }

    async fn delete_task(&self, task: &TaskRef) -> Result<(), Error> {
        let what = format!("task {}/{}", task.atespace, task.name);
        match self
            .client
            .clone()
            .delete_task(ax::DeleteTaskRequest {
                atespace: task.atespace.clone(),
                name: task.name.clone(),
            })
            .await
        {
            Ok(_) => Ok(()),
            Err(status) if status.code() == tonic::Code::NotFound => Ok(()),
            Err(status) => Err(Error::from_status(&what, &status)),
        }
    }

    async fn delete_workspace(&self, atespace: &str, name: &str) -> Result<(), Error> {
        match self
            .client
            .clone()
            .delete_workspace(ax::DeleteWorkspaceRequest {
                atespace: atespace.to_owned(),
                name: name.to_owned(),
            })
            .await
        {
            Ok(_) => Ok(()),
            Err(status) if status.code() == tonic::Code::NotFound => Ok(()),
            Err(status) => Err(Error::from_status(
                &format!("workspace {atespace}/{name}"),
                &status,
            )),
        }
    }

    async fn delete_gateway(&self, atespace: &str, name: &str) -> Result<(), Error> {
        match self
            .client
            .clone()
            .delete_gateway(ax::DeleteGatewayRequest {
                atespace: atespace.to_owned(),
                name: name.to_owned(),
            })
            .await
        {
            Ok(_) => Ok(()),
            Err(status) if status.code() == tonic::Code::NotFound => Ok(()),
            Err(status) => Err(Error::from_status(
                &format!("gateway {atespace}/{name}"),
                &status,
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(state: ax::TaskState, result: ax::TaskResult, exit_code: i32) -> ax::TaskStatus {
        ax::TaskStatus {
            state: state as i32,
            outcome: Some(ax::TaskOutcome {
                result: result as i32,
                exit_code,
                output: "ok\n".into(),
                ..ax::TaskOutcome::default()
            }),
            ..ax::TaskStatus::default()
        }
    }

    #[test]
    fn ax_s_states_in_tenir_s_words() {
        use ax::{TaskResult as R, TaskState as S};
        assert_eq!(
            state(&status(S::Completed, R::Succeeded, 0)),
            TaskState::Succeeded {
                exit_code: 0,
                output: "ok\n".into()
            }
        );
        assert!(matches!(
            state(&status(S::Completed, R::Failed, 3)),
            TaskState::Failed { exit_code: 3, .. }
        ));
        assert_eq!(
            state(&status(S::Working, R::Unspecified, 0)),
            TaskState::Working
        );
        assert_eq!(
            state(&status(S::Suspended, R::Unspecified, 0)),
            TaskState::Suspended
        );
        assert_eq!(
            state(&status(S::Cancelled, R::Unspecified, 0)),
            TaskState::Cancelled
        );
        assert!(state(&status(S::Completed, R::Succeeded, 0)).is_final());
        assert!(!state(&status(S::Working, R::Unspecified, 0)).is_final());
    }

    #[test]
    fn a_gateway_lets_out_its_hosts_over_https() {
        let mut gateway = Gateway {
            atespace: "growth".into(),
            name: "release-notes".into(),
            https_hosts: vec!["api.github.com".into()],
            injected: Vec::new(),
        };
        let rules = egress(&gateway);
        assert_eq!(
            rules[0].https.as_ref().unwrap().hostnames,
            ["api.github.com"]
        );
        gateway.https_hosts.clear();
        assert!(egress(&gateway).is_empty());
    }

    #[test]
    fn an_injected_credential_has_a_rule_of_its_own_and_reads_back() {
        let gateway = Gateway {
            atespace: "growth".into(),
            name: "release-notes".into(),
            https_hosts: vec!["api.github.com".into(), "github.com".into()],
            injected: vec![Injection {
                host: "api.openai.com".into(),
                header: "Authorization".into(),
                prefix: "Bearer ".into(),
                credential: Credential::Uri(
                    "ate-secret://k8s.io/default/tenir-runs-growth/growth-openai/token".into(),
                ),
            }],
        };
        let spec = ax::GatewaySpec {
            egress: egress(&gateway),
        };
        assert_eq!(spec.egress.len(), 2);
        let first = spec.egress[0].https.as_ref().unwrap();
        assert_eq!(first.hostnames, ["api.openai.com"]);
        assert_eq!(
            first.effects.as_ref().unwrap().replace_headers[0].header,
            "Authorization"
        );
        assert_eq!(gateway_of("growth", "release-notes", Some(&spec)), gateway);
    }
    #[test]
    fn an_actor_token_goes_to_agent_substrate_as_its_source_and_reads_back() {
        let gateway = Gateway {
            atespace: "growth".into(),
            name: "release-notes".into(),
            https_hosts: Vec::new(),
            injected: vec![Injection {
                host: "agents.tenir-door.svc".into(),
                header: "Authorization".into(),
                prefix: "Bearer ".into(),
                credential: Credential::ActorToken {
                    audiences: vec!["https://agents.tenir-door.svc".into()],
                    expiration_seconds: 600,
                },
            }],
        };
        let spec = ax::GatewaySpec {
            egress: egress(&gateway),
        };
        assert_eq!(spec.egress.len(), 1);
        let rule = spec.egress[0].https.as_ref().unwrap();
        assert_eq!(rule.hostnames, ["agents.tenir-door.svc"]);
        let header = &rule.effects.as_ref().unwrap().replace_headers[0];
        assert_eq!(header.header, "Authorization");
        assert_eq!(header.prefix, "Bearer ");
        // Exactly one of the two, as Agent Substrate requires.
        assert!(header.credential_uri.is_empty());
        let jwt = header.actor_jwt.as_ref().unwrap();
        assert_eq!(jwt.audiences, ["https://agents.tenir-door.svc"]);
        assert_eq!(jwt.expiration_seconds, 600);
        assert_eq!(gateway_of("growth", "release-notes", Some(&spec)), gateway);
    }
}
