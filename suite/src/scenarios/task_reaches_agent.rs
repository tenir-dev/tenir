// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A task's run that calls an agent, as far as a platform without agents
//! shows it: a step of first-task, on the platform it builds (AX and Agent
//! Substrate, on one node, and no door). A task calls an agent through the
//! door, which a platform has only once an agent is placed, and the
//! platform of agents does not fit beside AX on the suite's runners; so the
//! call itself is not shown here, and agent-first shows an agent's.
//!
//! What it shows is the run's half: the egress rule that puts a token for
//! the run's actor into its calls to the door, from Tenir's render through
//! the keeper's sync to AX, and from AX to Agent Substrate.
//!
//! 1. The record as merged, with chat naming an agent in `reach.agents`, is
//!    rendered by Tenir's renderer: chat's gateway holds the door's rule
//!    after its own.
//! 2. The keeper's reading of that gateway, and its AX client, put it into
//!    AX under a name of its own, so that the keeper's own gateway of chat
//!    is left alone; AX gives back what was put, the actor's token with it.
//! 3. A run's task, made from the rendered template as the run driver makes
//!    one, binds that gateway: AX makes the run's actor, suspended, and
//!    copies the gateway's rules into its egress policy. Agent Substrate's
//!    API, read as AX's own account (the keeper's has no right there on a
//!    platform without agents), holds the door's rule for that actor: the
//!    door's host, and a token for the door's audience, for the life the
//!    door takes.
//! 4. The task and the gateway are deleted.
//!
//! Waits: the actor's egress policy, 60 s at most after AX made the task,
//! read every 2 s.

use std::time::{Duration, Instant};

use anyhow::{Context, ensure};
use tenir_ax::{AxApi, Credential, TaskRef};
use tenir_packs::render::{ArgoCd, TaskTemplate, door, render};
use tenir_record::layout::RecordPath;
use tenir_record::values::WorkloadRef;

use super::common::lab;
use super::task::Setup;
use crate::substrate::Api;

/// The gateway and the task's template name the step uses in AX, beside
/// chat's own.
const NAME: &str = "chat-calls-agents";

/// AX's server's account, a global owner of Agent Substrate.
const AX_ACCOUNT: (&str, &str) = ("ax-system", "ax-server");

pub async fn run(setup: &Setup<'_>) -> anyhow::Result<()> {
    let cluster = setup.cluster;
    let lab = lab();
    let mut record = setup.head()?;
    let placed = record
        .platforms
        .get_mut(&lab)
        .and_then(|p| {
            p.workloads
                .iter_mut()
                .find(|w| w.workload.name.as_str() == "chat")
        })
        .context("chat is not placed")?;
    let agent = WorkloadRef::parse("growth/notes").map_err(|e| anyhow::anyhow!(e))?;
    placed.reach.agents = vec![agent.clone()];
    let packs = tenir_packs::Index::builtin().map_err(|e| anyhow::anyhow!("the packs: {e:?}"))?;
    let tree = render(&record, &lab, &packs, &ArgoCd).map_err(|e| {
        anyhow::anyhow!(
            "the render with chat reaching {agent}: {}",
            e.iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; ")
        )
    })?;

    // 1. The render.
    let gateway_path = RecordPath::parse(&format!("platform/{lab}/ax/gateways/growth-chat.yaml"))
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let rendered = tree
        .files
        .get(&gateway_path)
        .context("no gateway of chat rendered")?;
    println!(
        "  chat's gateway as rendered when chat reaches {agent}:\n{}",
        String::from_utf8_lossy(rendered)
    );
    let apps: Vec<serde_json::Value> = serde_saphyr::from_multiple(std::str::from_utf8(
        tree.files
            .get(
                &RecordPath::parse(&format!("platform/{lab}/apps/growth/chat.yaml"))
                    .map_err(|e| anyhow::anyhow!("{e}"))?,
            )
            .context("no task of chat rendered")?,
    )?)?;
    let mut template: TaskTemplate = serde_json::from_str(
        apps[0]["data"]["task.json"]
            .as_str()
            .context("no task.json in chat's template")?,
    )?;

    // 2. Into AX, through the keeper's own reading and AX client.
    record
        .files
        .insert(gateway_path.to_string(), rendered.clone());
    let (desired, errors) = tenir_keeper::ax_sync::desired(&record, &lab);
    ensure!(errors.is_empty(), "the keeper's reading: {errors:?}");
    let mut gateway = desired
        .gateways
        .into_iter()
        .find(|g| g.atespace == "growth" && g.name == "chat")
        .context("the keeper read no gateway of chat")?;
    let token = Credential::ActorToken {
        audiences: vec![door::AUDIENCE.to_owned()],
        expiration_seconds: i64::from(door::ACTOR_TOKEN_SECONDS),
    };
    ensure!(
        gateway
            .injected
            .iter()
            .any(|i| i.host == door::HOST && i.credential == token),
        "the keeper read no token for the door in chat's gateway: {gateway:?}"
    );
    gateway.name = NAME.to_owned();
    let ax = tenir_ax::Ax::connect(&setup.ax_url()?).await?;
    ax.ensure_gateway(&gateway).await?;
    let held = ax
        .gateway("growth", NAME)
        .await?
        .context("AX holds no gateway it was given")?;
    println!("  AX holds the gateway {NAME}: {held:?}");
    ensure!(
        held == gateway,
        "AX gives back another gateway than it was given: {held:?}"
    );

    // 3. A run's task binds it; Agent Substrate holds the rule for its actor.
    template.name = NAME.to_owned();
    template.gateway = Some(NAME.to_owned());
    let run = tenir_keeper::run::run_id(jiff::Timestamp::now(), std::process::id());
    let task = tenir_keeper::run::task(&template, &run);
    let made = ax.create_task(&task).await?;
    let outcome = actor_holds_the_rule(cluster, &made).await;
    // 4. Whatever came of it.
    let deleted = ax.delete_task(&made).await;
    let gone = ax.delete_gateway("growth", NAME).await;
    outcome?;
    deleted.context("deleting the run's task")?;
    gone.context("deleting the gateway")?;
    println!(
        "  a task that reaches an agent: its run's actor {}/{} holds the door's rule in Agent Substrate, from Tenir's render through AX; the call itself needs the door, which this platform has not",
        made.atespace, made.name
    );
    Ok(())
}

/// Agent Substrate's egress policy of the run's actor, read until it holds
/// the door's rule, 60 s at most.
async fn actor_holds_the_rule(
    cluster: &crate::cluster::Cluster,
    task: &TaskRef,
) -> anyhow::Result<()> {
    let api = Api::as_account(AX_ACCOUNT.0, AX_ACCOUNT.1);
    let control = api.control(cluster).await?;
    let started = Instant::now();
    loop {
        let read = control
            .get_egress_policy(&task.atespace, &task.name)
            .await
            .with_context(|| {
                format!(
                    "the egress policy of {}/{} at {}",
                    task.atespace,
                    task.name,
                    api.address()
                )
            });
        if let Ok(policy) = &read {
            let door_rule = policy.rules.iter().find_map(|r| {
                let https = r.https.as_ref()?;
                https
                    .hostnames
                    .iter()
                    .any(|h| h == door::HOST)
                    .then_some(https)
            });
            if let Some(https) = door_rule {
                println!("  Agent Substrate's egress policy of the run's actor: {policy:#?}");
                let token = https
                    .effects
                    .as_ref()
                    .and_then(|e| e.replace_headers.first())
                    .context("the door's rule puts nothing into a header")?;
                ensure!(
                    token.header == "Authorization" && token.credential_uri.is_empty(),
                    "the door's rule in Agent Substrate: {token:?}"
                );
                let jwt = token
                    .actor_jwt
                    .as_ref()
                    .context("the door's rule in Agent Substrate holds no actor's token")?;
                ensure!(
                    jwt.audiences == [door::AUDIENCE]
                        && jwt.expiration_seconds == i64::from(door::ACTOR_TOKEN_SECONDS),
                    "the actor's token in Agent Substrate: {jwt:?}"
                );
                return Ok(());
            }
        }
        ensure!(
            started.elapsed() < Duration::from_secs(60),
            "the run's actor {}/{} holds no door's rule in Agent Substrate 60 s after AX made it: {read:?}",
            task.atespace,
            task.name
        );
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}
