// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir declare <image> --team <team>`: a pull request in the caller's
//! name that adds a minimal workload file at
//! `workloads/<team>/<name>/workload.yaml`. Tenir picks it up and drafts the
//! rest. The charter lets only a member of the team declare.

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
    let change = tenir_api::actions::declaration(&args.image, &team, &name)?;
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
    let change = tenir_api::actions::declare(&record, &session.login, &args.image, &team, &name)?;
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
        assert_eq!(workload.image.to_string(), "ghcr.io/acme/notes-agent:1.0");
    }
}
