// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir declare <image> --team <team>`: a pull request in the caller's
//! name that adds a minimal workload file at
//! `workloads/<team>/<name>/workload.yaml`. Tenir picks it up and drafts the
//! rest. The charter lets only a member of the team declare. With
//! `--agent`, the image serves HTTP as an agent, and `--caller` names who
//! may call it. With `--model`, there is no image: Tenir reads the model's
//! files, and `--caller` and `--traffic` say what only the team knows.

use std::process::ExitCode;

use anyhow::{Context, anyhow, bail};
use tenir_api::actions::{self, DeclaredModel};
use tenir_api::said::WaitsAlready;
use tenir_githost::NewChange;
use tenir_githost::local::LocalHost;
use tenir_githost::repo::Identity;
use tenir_record::agent::Caller;
use tenir_record::values::{Login, ModelSource};
use tenir_record::{Name, Snapshot};

use super::on::Anywhere;

/// A run's task is named from the workload and a run id, within AX's 63.
const MAX_NAME: usize = 42;

#[derive(Debug, clap::Args)]
#[command(
    group(clap::ArgGroup::new("what").required(true).args(["image", "model"])),
    group(clap::ArgGroup::new("called").args(["agent", "model"]))
)]
pub struct Declare {
    /// The image, such as ghcr.io/acme/agent:1.4.
    pub image: Option<String>,
    /// A model on Hugging Face instead of an image, such as
    /// hf://Qwen/Qwen3-8B, with :revision or without. Models are not ready
    /// in this build.
    #[arg(long, value_name = "SOURCE")]
    pub model: Option<String>,
    /// The team that owns the workload.
    #[arg(long)]
    pub team: String,
    /// The workload's name. Without it, the last name of the image or model.
    #[arg(long)]
    pub name: Option<String>,
    /// The image serves HTTP on port 80 as an agent, rather than running as a task.
    #[arg(long)]
    pub agent: bool,
    /// Who may call the agent or the model: team/name for a Tenir task or
    /// agent, or pod:namespace/account for a pod's service account. Repeat it
    /// for each.
    #[arg(long, value_name = "CALLER", requires = "called")]
    pub caller: Vec<String>,
    /// A file with the classes of the model's calls and what each is
    /// promised, as the workload file has them under traffic:. Without it,
    /// Tenir asks for them on the pull request.
    #[arg(
        long,
        value_name = "FILE",
        requires = "model",
        conflicts_with = "image"
    )]
    pub traffic: Option<std::path::PathBuf>,
    /// Print the file instead of opening the pull request.
    #[arg(long)]
    pub dry_run: bool,
    #[command(flatten)]
    pub at: Anywhere,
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

/// What is declared, as the command line says it.
#[derive(Debug)]
enum What {
    Task {
        image: String,
        team: Name,
        name: Name,
    },
    Agent {
        image: String,
        team: Name,
        name: Name,
        callers: Vec<Caller>,
    },
    Model(DeclaredModel),
}

impl What {
    fn read(args: &Declare) -> anyhow::Result<Self> {
        let team = Name::new(args.team.as_str()).map_err(|e| anyhow!("--team: {e}"))?;
        let name = args
            .name
            .as_deref()
            .map(|name| Name::new(name).map_err(|e| anyhow!("--name: {e}")))
            .transpose()?;
        let callers = args
            .caller
            .iter()
            .map(|c| Caller::parse(c).map_err(|e| anyhow!("--caller: {e}")))
            .collect::<anyhow::Result<Vec<_>>>()?;
        if let Some(source) = &args.model {
            if !source.contains("://") {
                bail!(
                    "--model: {source} does not say where the model is: write it as hf://owner/model"
                );
            }
            let source = ModelSource::parse(source).map_err(|e| anyhow!("--model: {e}"))?;
            let name = match name {
                Some(name) => name,
                None => actions::name_of_model(&source)?,
            };
            let traffic = args
                .traffic
                .as_ref()
                .map(|file| {
                    std::fs::read_to_string(file)
                        .with_context(|| format!("--traffic: reading {}", file.display()))
                })
                .transpose()?;
            return Ok(What::Model(DeclaredModel {
                source,
                team,
                name,
                callers,
                traffic,
            }));
        }
        let image = args.image.clone().unwrap_or_default();
        let name = match name {
            Some(name) => name,
            None => name_of(&image)?,
        };
        if name.as_str().len() > MAX_NAME {
            bail!("--name: at most {MAX_NAME} characters, so that its tasks' names fit AX's 63");
        }
        if args.agent {
            check_agent_name(&name)?;
            return Ok(What::Agent {
                image,
                team,
                name,
                callers,
            });
        }
        Ok(What::Task { image, team, name })
    }

    /// The pull request, before anyone is asked who declares it.
    fn change(&self) -> anyhow::Result<NewChange> {
        match self {
            What::Task { image, team, name } => actions::declaration(image, team, name),
            What::Agent {
                image,
                team,
                name,
                callers,
            } => actions::agent_declaration(image, team, name, callers),
            What::Model(model) => actions::model_declaration(model),
        }
    }

    /// The workload, as `<team>/<name>`.
    fn workload(&self) -> String {
        let (team, name) = match self {
            What::Task { team, name, .. } | What::Agent { team, name, .. } => (team, name),
            What::Model(model) => (&model.team, &model.name),
        };
        format!("{team}/{name}")
    }

    /// The pull request in `login`'s name, when the charter lets them.
    fn declare(&self, record: &Snapshot, login: &Login) -> anyhow::Result<NewChange> {
        match self {
            What::Task { image, team, name } => actions::declare(record, login, image, team, name),
            What::Agent {
                image,
                team,
                name,
                callers,
            } => actions::declare_agent(record, login, image, team, name, callers),
            What::Model(model) => actions::declare_model(record, login, model),
        }
    }
}

pub fn run(args: &Declare) -> anyhow::Result<ExitCode> {
    if args.model.is_some() && !tenir_keeper::model::declared::served() {
        // The gate would refuse it, so nothing is opened for one.
        bail!(
            "{} does not serve models yet, so nothing was opened",
            concat!("Tenir ", env!("CARGO_PKG_VERSION"))
        );
    }
    let what = What::read(args)?;
    let change = what.change()?;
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
    let session = args.at.session()?;
    let change = what.declare(&session.record, &session.login)?;
    let title = change.title.clone();
    let opened = match session.open_only(change) {
        Ok(opened) => opened,
        // The same is declared: there is nothing to do again, and it goes on
        // from where it stands.
        Err(e) => {
            let already = e.downcast_ref::<WaitsAlready>().filter(|w| w.same);
            let Some(already) = already else {
                return Err(e);
            };
            // It names the command that goes on, for the cluster meant.
            let accept = format!("tenir accept {}", what.workload());
            let flag = super::known::flag_for(session.cluster());
            println!(
                "{}",
                already
                    .to_string()
                    .replace(&accept, &format!("{accept}{flag}"))
            );
            return Ok(ExitCode::SUCCESS);
        }
    };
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

    fn read(args: &[&str]) -> Result<What, String> {
        #[derive(clap::Parser)]
        struct Cli {
            #[command(flatten)]
            declare: Declare,
        }
        let args = ["declare", "--team", "support"].iter().chain(args);
        let cli = <Cli as clap::Parser>::try_parse_from(args).map_err(|e| e.to_string())?;
        What::read(&cli.declare).map_err(|e| format!("{e:#}"))
    }

    /// The workload file that the pull request adds.
    fn file(what: &What) -> String {
        let change = what.change().unwrap();
        let mut files = change.files.into_values().flatten();
        String::from_utf8(files.next().unwrap()).unwrap()
    }

    #[test]
    fn a_model_is_declared_with_what_only_its_team_knows() {
        let dir = tempfile::tempdir().unwrap();
        let traffic = dir.path().join("traffic.yaml");
        std::fs::write(
            &traffic,
            "# What the assistant sends.\nchat:\n  shape: { prompt: 2300, output: 250 }\n  slo: { ttft: 1s, tpot: 50ms, goodput: 99% }\n\nbatch:\n  shape: { prompt: 1500, output: 120 }\n  sheddable: true\n",
        )
        .unwrap();
        let what = read(&[
            "--model",
            "hf://Qwen/Qwen3.6-27B-FP8",
            "--name",
            "support-assistant",
            "--caller",
            "growth/triage",
            "--caller",
            "pod:support-apps/assistant",
            "--traffic",
            traffic.to_str().unwrap(),
        ])
        .unwrap();
        insta::assert_snapshot!(file(&what), @r#"
        # Declared with tenir declare. Tenir reads the model's files and posts the rest of this file in its card.
        kind: Workload
        version: v1alpha1
        type: model
        team: support
        model:
          source: hf://Qwen/Qwen3.6-27B-FP8
        serve:
          callers: ["growth/triage", "pod:support-apps/assistant"]
        traffic:
          # What the assistant sends.
          chat:
            shape: { prompt: 2300, output: 250 }
            slo: { ttft: 1s, tpot: 50ms, goodput: 99% }

          batch:
            shape: { prompt: 1500, output: 120 }
            sheddable: true
        "#);
        let workload: Workload = from_yaml(&file(&what)).unwrap();
        // What is left is Tenir's to fill in.
        assert_eq!(workload.completeness(0), Completeness::Declared);
        let classes = workload.model.unwrap().traffic;
        let classes: Vec<&str> = classes.names().map(Name::as_str).collect();
        assert_eq!(classes, ["chat", "batch"]);
    }

    #[test]
    fn a_model_is_declared_with_its_source_alone() {
        let what = read(&["--model", "hf://Qwen/Qwen3.6-27B-FP8:main"]).unwrap();
        insta::assert_snapshot!(file(&what), @"
        # Declared with tenir declare. Tenir reads the model's files and posts the rest of this file in its card.
        kind: Workload
        version: v1alpha1
        type: model
        team: support
        model:
          source: hf://Qwen/Qwen3.6-27B-FP8:main
        ");
        let change = what.change().unwrap();
        assert_eq!(change.branch, "declare/support/qwen3-6-27b-fp8");
        insta::assert_snapshot!(change.body, @"Declared with `tenir declare --model` from `hf://Qwen/Qwen3.6-27B-FP8:main`. Tenir reads the model's files, without a GPU, and posts its card here with the rest of the workload file, which `tenir accept` commits in your name. What only you can say, it asks for here first.");
    }

    #[test]
    fn a_model_s_command_line_says_what_is_wrong_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let written = |name: &str, text: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, text).unwrap();
            path.to_str().unwrap().to_owned()
        };
        let model = ["--model", "hf://x/y"];
        let said = |more: &[&str]| {
            let args: Vec<&str> = model.iter().chain(more).copied().collect();
            read(&args)
                .and_then(|what| what.change().map_err(|e| format!("{e:#}")))
                .unwrap_err()
        };
        let whole = written("whole.yaml", "traffic:\n  chat: {}\n");
        let empty = written("empty.yaml", "# nothing yet\n");
        let broken = written("broken.yaml", "chat: { shape: { prompt: 10 } }\n");
        let mut all = vec![
            said(&["--traffic", &whole]),
            said(&["--traffic", &empty]),
            said(&["--traffic", &broken]),
            said(&["--name", "a-name-that-is-longer-than-thirty"]),
        ];
        for source in ["s3://acme/y", "pvc://acme/y", "Qwen/Qwen3-8B"] {
            let what = read(&["--model", source]);
            all.push(
                what.and_then(|w| w.change().map(|_| ()).map_err(|e| format!("{e:#}")))
                    .unwrap_err(),
            );
        }
        insta::assert_snapshot!(all.join("\n"), @"
        the traffic file holds what comes under `traffic:` in the workload file: leave that line out, and start with a class, such as `chat:`
        the traffic file has no class of calls: start with one, such as `chat:`
        the traffic file would not read: traffic.chat.shape: it lacks output, how long an answer is in tokens: write output: 300, or your own number
        the name a-name-that-is-longer-than-thirty is 33 characters: a model's name has at most 30; give another with --name
        s3://acme/y: a model can come only from Hugging Face today: put it there, private if it has to be, and write it as `hf://owner/model`
        pvc://acme/y: a model can come only from Hugging Face today: put it there, private if it has to be, and write it as `hf://owner/model`
        --model: Qwen/Qwen3-8B does not say where the model is: write it as hf://owner/model
        ");

        // An image and a model are not declared together, and neither is
        // left out.
        for args in [
            &["--model", "hf://x/y", "ghcr.io/acme/a:1"][..],
            &["--model", "hf://x/y", "--agent"],
            &["ghcr.io/acme/a:1", "--caller", "growth/triage"],
            &["ghcr.io/acme/a:1", "--traffic", "t.yaml"],
            &[],
        ] {
            assert!(read(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn the_name_comes_from_the_model() {
        for (source, name) in [
            ("hf://Qwen/Qwen3.6-27B-FP8", "qwen3-6-27b-fp8"),
            (
                "hf://meta-llama/Llama-3.3-70B-Instruct:main",
                "llama-3-3-70b-instruct",
            ),
            ("hf://x/01-ai_Yi", "model-01-ai-yi"),
            (
                "hf://nvidia/Llama-3.1-Nemotron-70B-Instruct-HF",
                "llama-3-1-nemotron-70b",
            ),
            (
                "hf://x/averyveryverylongnameofonewordalone",
                "averyveryverylongnameofoneword",
            ),
        ] {
            let source = ModelSource::parse(source).unwrap();
            let found = actions::name_of_model(&source).unwrap();
            assert_eq!(found.as_str(), name, "{source}");
            assert!(tenir_record::model::name_problems(&found).is_empty());
        }
    }
}
