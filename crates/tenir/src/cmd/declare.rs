// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir declare <image> --team <team>`: a pull request in the caller's
//! name that adds a minimal workload file at
//! `workloads/<team>/<name>/workload.yaml`. Tenir picks it up and drafts the
//! rest. The charter lets only a member of the team declare. With
//! `--agent`, the image serves HTTP as an agent, and `--caller` names who
//! may call it.

use std::process::ExitCode;

use anyhow::{Context, anyhow, bail};
use tenir_githost::local::LocalHost;
use tenir_githost::repo::Identity;
use tenir_record::Name;

use super::on::On;

/// A run's task is named from the workload and a run id, within AX's 63.
const MAX_NAME: usize = 42;

#[derive(Debug, clap::Args)]
pub struct Declare {
    /// The image, such as ghcr.io/acme/agent:1.4.
    pub image: String,
    /// The team that owns the workload.
    #[arg(long)]
    pub team: String,
    /// The workload's name. Without it, the image's last name.
    #[arg(long)]
    pub name: Option<String>,
    /// The image serves HTTP on port 80 as an agent, rather than running as a task.
    #[arg(long)]
    pub agent: bool,
    /// Who may call the agent: team/name for a Tenir task or agent, or
    /// pod:namespace/account for a pod's service account. Repeat it for each.
    #[arg(long, value_name = "CALLER", requires = "agent")]
    pub caller: Vec<String>,
    /// Print the file instead of opening the pull request.
    #[arg(long)]
    pub dry_run: bool,
    #[command(flatten)]
    pub on: On,
}

/// Tenir's local Git host at `root`, acting for `login`.
pub fn local_host(root: &std::path::Path, login: &str) -> anyhow::Result<LocalHost> {
    LocalHost::open(
        root,
        login,
        Identity {
            name: login.to_owned(),
            email: format!("{login}@users.noreply.local"),
        },
        super::verify::local_gate(),
    )
    .with_context(|| format!("opening the local record at {}", root.display()))
}

/// What an agent's name may not be, before anything is opened: too long, or
/// ending in `-tmpl`, which is how a task's template is named in the same
/// atespace.
fn check_agent_name(name: &Name) -> anyhow::Result<()> {
    if name.as_str().len() > tenir_record::agent::AGENT_NAME_MAX {
        bail!(
            "--name: an agent's name is at most {} characters",
            tenir_record::agent::AGENT_NAME_MAX
        );
    }
    if name
        .as_str()
        .ends_with(tenir_record::agent::TASK_TEMPLATE_END)
    {
        bail!(
            "--name: an agent's name does not end in '{}': a task's template in the same atespace is named that way",
            tenir_record::agent::TASK_TEMPLATE_END
        );
    }
    Ok(())
}

/// The workload's name from the image's: its last path segment, without the
/// tag or digest, as a name.
pub fn name_of(image: &str) -> anyhow::Result<Name> {
    let repository = image.split('@').next().unwrap_or(image);
    let last = repository.rsplit('/').next().unwrap_or(repository);
    let last = last.split(':').next().unwrap_or(last);
    let mut name: String = last
        .chars()
        .map(|c| {
            let c = c.to_ascii_lowercase();
            if c.is_ascii_alphanumeric() { c } else { '-' }
        })
        .collect();
    name.truncate(MAX_NAME);
    let name = name.trim_matches('-').to_owned();
    Name::new(name.clone()).map_err(|e| anyhow!("{name:?} from {image}: {e}; give --name"))
}

pub fn run(args: &Declare) -> anyhow::Result<ExitCode> {
    let team = Name::new(args.team.as_str()).map_err(|e| anyhow!("--team: {e}"))?;
    let name = match &args.name {
        Some(name) => Name::new(name.as_str()).map_err(|e| anyhow!("--name: {e}"))?,
        None => name_of(&args.image)?,
    };
    if name.as_str().len() > MAX_NAME {
        bail!("--name: at most {MAX_NAME} characters, so that its tasks' names fit AX's 63");
    }
    let callers = args
        .caller
        .iter()
        .map(|c| tenir_record::agent::Caller::parse(c).map_err(|e| anyhow!("--caller: {e}")))
        .collect::<anyhow::Result<Vec<_>>>()?;
    if args.agent {
        check_agent_name(&name)?;
    }
    let change = if args.agent {
        tenir_api::actions::agent_declaration(&args.image, &team, &name, &callers)?
    } else {
        tenir_api::actions::declaration(&args.image, &team, &name)?
    };
    if args.dry_run {
        println!("{} on a branch {}", change.title, change.branch);
        for (path, content) in &change.files {
            println!("=== {path}");
            print!(
                "{}",
                String::from_utf8_lossy(content.as_deref().unwrap_or_default())
            );
        }
        return Ok(ExitCode::SUCCESS);
    }
    let session = args.on.session()?;
    let record = session.record()?;
    let change = if args.agent {
        tenir_api::actions::declare_agent(
            &record,
            &session.login,
            &args.image,
            &team,
            &name,
            &callers,
        )?
    } else {
        tenir_api::actions::declare(&record, &session.login, &args.image, &team, &name)?
    };
    let title = change.title.clone();
    let opened = session
        .open_only(change)
        .context("opening the declaration")?;
    println!("{title} is {opened}");
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tenir_record::parse::from_yaml;
    use tenir_record::workload::{Completeness, Workload};

    #[test]
    fn the_name_comes_from_the_image() {
        for (image, name) in [
            (
                "ghcr.io/acme/release-notes-agent:1.4",
                "release-notes-agent",
            ),
            ("docker.io/library/python@sha256:c61c", "python"),
            ("localhost:5001/team/My_Agent", "my-agent"),
        ] {
            assert_eq!(name_of(image).unwrap().as_str(), name, "{image}");
        }
    }

    #[test]
    fn a_declaration_is_a_declared_workload_on_its_own_branch() {
        let team = Name::new("growth").unwrap();
        let name = Name::new("notes").unwrap();
        let change =
            tenir_api::actions::declaration("ghcr.io/acme/notes-agent:1.0", &team, &name).unwrap();
        assert_eq!(change.branch, "declare/growth/notes");
        // The draft comes as a card: Tenir pushes nothing onto the pull request.
        assert!(
            change.body.contains("posts its card here") && !change.body.contains("push"),
            "{}",
            change.body
        );
        let text = String::from_utf8(
            change.files["workloads/growth/notes/workload.yaml"]
                .clone()
                .unwrap(),
        )
        .unwrap();
        let workload: Workload = from_yaml(&text).unwrap();
        assert_eq!(workload.completeness(0), Completeness::Declared);
        assert_eq!(
            workload.image.unwrap().to_string(),
            "ghcr.io/acme/notes-agent:1.0"
        );
    }

    #[test]
    fn an_agent_s_declaration_names_its_type_and_callers_and_is_declared() {
        let team = Name::new("growth").unwrap();
        let name = Name::new("notes").unwrap();
        let callers = [
            tenir_record::agent::Caller::parse("pod:agent-callers/caller-a").unwrap(),
            tenir_record::agent::Caller::parse("support/triage").unwrap(),
        ];
        let change =
            tenir_api::actions::agent_declaration("ghcr.io/acme/notes:1.0", &team, &name, &callers)
                .unwrap();
        let text = String::from_utf8(
            change.files["workloads/growth/notes/workload.yaml"]
                .clone()
                .unwrap(),
        )
        .unwrap();
        let workload: Workload = from_yaml(&text).unwrap();
        assert!(workload.workload_type.has_sessions());
        assert_eq!(workload.completeness(0), Completeness::Declared);
        let serve = workload.serve.unwrap();
        assert_eq!(serve.callers, callers);
        assert!(serve.ready.is_none() && serve.resume_within.is_none());
        assert!(workload.allocation.is_none() && workload.keep.is_none());
    }

    #[test]
    fn an_agent_cannot_be_declared_under_a_name_ending_in_tmpl() {
        let name = |n: &str| Name::new(n).unwrap();
        let error = check_agent_name(&name("echo-s91f434-d0d8-tmpl"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("does not end in '-tmpl'"), "{error}");
        for ok in ["tmpl", "notes-tmpls", "tmpl-notes"] {
            assert!(check_agent_name(&name(ok)).is_ok(), "{ok}");
        }
    }
}
