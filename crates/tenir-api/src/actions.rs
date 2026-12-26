// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Each action, from the record and the person: the charter decides first
//! whether the person may take it, so that a refused action opens no pull
//! request, and then the change is the one the CLI's command makes.

use anyhow::{Context, anyhow, bail};
use tenir_githost::NewChange;
use tenir_record::agent::Caller;
use tenir_record::charter::{Charter, WorkloadType};
use tenir_record::decision::{Answer, Crew, Decision};
use tenir_record::model::{NAME_MAX as MODEL_NAME_MAX, name_problems, team_problem};
use tenir_record::parse::from_yaml;
use tenir_record::values::{Login, ModelSource, Timestamp, WorkloadRef};
use tenir_record::workload::{Completeness, Workload};
use tenir_record::{Name, Snapshot};

use crate::Refused;
use crate::leaving::{is_model, placed};

/// The longest workload name a declaration takes from an image.
const MAX_NAME: usize = 40;

/// The record's one charter.
pub fn charter(record: &Snapshot) -> anyhow::Result<&Charter> {
    let mut charters = record.charters.values();
    match (charters.next(), charters.next()) {
        (Some(charter), None) => Ok(charter),
        _ => bail!(
            "the record holds {} charters, and an action needs one",
            record.charters.len()
        ),
    }
}

/// Whether the charter names the person in the crew.
pub fn member(charter: &Charter, crew: &Crew, login: &Login) -> bool {
    match crew {
        Crew::Ops => charter.people.ops.iter().any(|l| l == login),
        Crew::Team(team) => charter
            .people
            .teams
            .get(team)
            .is_some_and(|members| members.iter().any(|l| l == login)),
    }
}

fn may(charter: &Charter, crew: &Crew, login: &Login, what: &str) -> Result<(), Refused> {
    if member(charter, crew, login) {
        Ok(())
    } else {
        Err(Refused {
            login: login.to_string(),
            what: what.to_owned(),
            crew: crew.to_string(),
        })
    }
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

/// Declare: what the owner points at, and nothing Tenir drafts.
pub fn declare(
    record: &Snapshot,
    login: &Login,
    image: &str,
    team: &Name,
    name: &Name,
) -> anyhow::Result<NewChange> {
    may(
        charter(record)?,
        &Crew::Team(team.clone()),
        login,
        &format!("declare {team}/{name}"),
    )?;
    declaration(image, team, name)
}

/// Declare an agent: what the owner points at, the callers that may use
/// it, and nothing Tenir drafts.
pub fn declare_agent(
    record: &Snapshot,
    login: &Login,
    image: &str,
    team: &Name,
    name: &Name,
    callers: &[Caller],
) -> anyhow::Result<NewChange> {
    may(
        charter(record)?,
        &Crew::Team(team.clone()),
        login,
        &format!("declare {team}/{name}"),
    )?;
    agent_declaration(image, team, name, callers)
}

/// The declaration of an agent, as `tenir declare --agent --dry-run` shows
/// it: its image and its callers. Tenir drafts the rest from the image.
pub fn agent_declaration(
    image: &str,
    team: &Name,
    name: &Name,
    callers: &[Caller],
) -> anyhow::Result<NewChange> {
    let mut text = format!(
        "# Declared with tenir declare. Tenir drafts the rest of this file in its card on this pull request.\nkind: Workload\nversion: v1alpha1\ntype: agent\nteam: {team}\nimage: {image}\n"
    );
    if !callers.is_empty() {
        let listed: Vec<String> = callers.iter().map(|c| format!("\"{c}\"")).collect();
        text.push_str(&format!("serve:\n  callers: [{}]\n", listed.join(", ")));
    }
    let workload: Workload = from_yaml(&text).map_err(|errors| {
        let lines: Vec<String> = errors.iter().map(ToString::to_string).collect();
        anyhow!("the workload file would not read: {}", lines.join("; "))
    })?;
    debug_assert_eq!(workload.completeness(0), Completeness::Declared);
    Ok(NewChange {
        branch: format!("declare/{team}/{name}"),
        title: format!("Declare {team}/{name}"),
        body: format!(
            "Declared with `tenir declare --agent` from `{image}`. Tenir inspects the image, copies it into the charter's registry by its digest, and posts the completed workload file on this pull request. Where no person must approve it, the keeper also tries the agent's image once before its card, and the card says when it was not tried and why."
        ),
        files: [(
            format!("workloads/{team}/{name}/workload.yaml"),
            Some(text.into_bytes()),
        )]
        .into(),
    })
}

/// What `tenir declare --model` declares: where the model is, whose it is,
/// and what only its team can say of it, as far as they say it there.
#[derive(Debug, Clone)]
pub struct DeclaredModel {
    /// Where the model is, as `hf://owner/model` with a revision or none.
    pub source: ModelSource,
    pub team: Name,
    pub name: Name,
    pub callers: Vec<Caller>,
    /// The classes of its calls, as the workload file has them under
    /// `traffic:`.
    pub traffic: Option<String>,
}

/// What a source that Tenir cannot read is told, by the command and on a
/// pull request alike.
pub const ONLY_HUGGING_FACE: &str = "a model can come only from Hugging Face today: put it there, private if it has to be, and write it as `hf://owner/model`";

/// Whether Tenir can read what a model at `source` needs.
pub fn is_readable(source: &ModelSource) -> bool {
    source.as_str().starts_with("hf://")
}

/// The workload's name from the model's: the part after the owner, in small
/// letters, cut between two words where it is too long for a model's name.
pub fn name_of_model(source: &ModelSource) -> anyhow::Result<Name> {
    let whole = source.as_str();
    let path = whole.split_once("://").map_or(whole, |(_, path)| path);
    let path = path.split(':').next().unwrap_or(path);
    let last = path.rsplit('/').next().unwrap_or(path);
    let words: String = last
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let words: Vec<&str> = words.split('-').filter(|w| !w.is_empty()).collect();
    let mut name = if last.starts_with(|c: char| c.is_ascii_digit()) {
        "model".to_owned()
    } else {
        String::new()
    };
    for word in words {
        let hyphen = usize::from(!name.is_empty());
        if name.len() + hyphen + word.len() > MODEL_NAME_MAX {
            if name.is_empty() {
                name.extend(word.chars().take(MODEL_NAME_MAX));
            }
            break;
        }
        if hyphen == 1 {
            name.push('-');
        }
        name.push_str(word);
    }
    Name::new(name.clone()).map_err(|e| anyhow!("{name:?} from {whole}: {e}; give --name"))
}

/// Declare a model: what the team points at and what only they can say of
/// it, and nothing Tenir reads from its files.
pub fn declare_model(
    record: &Snapshot,
    login: &Login,
    model: &DeclaredModel,
) -> anyhow::Result<NewChange> {
    let (team, name) = (&model.team, &model.name);
    may(
        charter(record)?,
        &Crew::Team(team.clone()),
        login,
        &format!("declare {team}/{name}"),
    )?;
    model_declaration(model)
}

/// The declaration of a model, as `tenir declare --model --dry-run` shows
/// it.
pub fn model_declaration(model: &DeclaredModel) -> anyhow::Result<NewChange> {
    let DeclaredModel {
        source, team, name, ..
    } = model;
    if !is_readable(source) {
        bail!("{source}: {ONLY_HUGGING_FACE}");
    }
    if let Some(why) = name_problems(name).first() {
        bail!("the name {name} {why}; give another with --name");
    }
    if let Some(why) = team_problem(team) {
        bail!("the team's name {team} {why}");
    }
    let mut text = format!(
        "# Declared with tenir declare. Tenir reads the model's files and posts the rest of this file in its card.\nkind: Workload\nversion: v1alpha1\ntype: model\nteam: {team}\nmodel:\n  source: {source}\n"
    );
    if !model.callers.is_empty() {
        let listed: Vec<String> = model.callers.iter().map(|c| format!("\"{c}\"")).collect();
        text.push_str(&format!("serve:\n  callers: [{}]\n", listed.join(", ")));
    }
    // The file is read without its classes first, so that what is wrong
    // after that is wrong in the classes.
    parsed_workload(&text).map_err(|why| anyhow!("the workload file would not read: {why}"))?;
    if let Some(traffic) = &model.traffic {
        text.push_str("traffic:\n");
        for line in traffic.lines() {
            if !line.trim().is_empty() {
                text.push_str("  ");
                text.push_str(line.trim_end());
            }
            text.push('\n');
        }
        let read = parsed_workload(&text).map_err(|why| {
            let whole = traffic
                .lines()
                .find(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
                .is_some_and(|l| l.trim_end() == "traffic:");
            if whole {
                anyhow!("the traffic file holds what comes under `traffic:` in the workload file: leave that line out, and start with a class, such as `chat:`")
            } else {
                anyhow!("the traffic file would not read: {why}")
            }
        })?;
        if read.model.is_none_or(|m| m.traffic.is_empty()) {
            bail!("the traffic file has no class of calls: start with one, such as `chat:`");
        }
    }
    Ok(NewChange {
        branch: format!("declare/{team}/{name}"),
        title: format!("Declare {team}/{name}"),
        body: format!(
            "Declared with `tenir declare --model` from `{source}`. Tenir reads the model's files, without a GPU, and posts its card here with the rest of the workload file, which `tenir accept` commits in your name. What only you can say, it asks for here first."
        ),
        files: [(
            format!("workloads/{team}/{name}/workload.yaml"),
            Some(text.into_bytes()),
        )]
        .into(),
    })
}

fn parsed_workload(text: &str) -> Result<Workload, String> {
    from_yaml(text).map_err(|errors| {
        let lines: Vec<String> = errors.iter().map(ToString::to_string).collect();
        lines.join("; ")
    })
}

/// The declaration itself, as `tenir declare --dry-run` shows it.
pub fn declaration(image: &str, team: &Name, name: &Name) -> anyhow::Result<NewChange> {
    let text = format!(
        "# Declared with tenir declare. Tenir drafts the rest of this file in its card on this pull request.\nkind: Workload\nversion: v1alpha1\ntype: task\nteam: {team}\nimage: {image}\n"
    );
    let workload: Workload = from_yaml(&text).map_err(|errors| {
        let lines: Vec<String> = errors.iter().map(ToString::to_string).collect();
        anyhow!("the workload file would not read: {}", lines.join("; "))
    })?;
    debug_assert_eq!(workload.completeness(0), Completeness::Declared);
    Ok(NewChange {
        branch: format!("declare/{team}/{name}"),
        title: format!("Declare {team}/{name}"),
        body: format!(
            "Declared with `tenir declare` from `{image}`. Tenir inspects the image, wraps it, runs it once, then posts its card here with the drafted files, which `tenir accept` commits in your name."
        ),
        files: [(
            format!("workloads/{team}/{name}/workload.yaml"),
            Some(text.into_bytes()),
        )]
        .into(),
    })
}

/// Accept: whether the person may accept a declaration of the workload. The
/// acceptance itself is merging the declaration's pull request.
pub fn accept(record: &Snapshot, login: &Login, workload: &WorkloadRef) -> anyhow::Result<()> {
    may(
        charter(record)?,
        &Crew::Team(workload.team.clone()),
        login,
        &format!("accept {workload}"),
    )?;
    Ok(())
}

/// Decide: the decision with the answer, for the crew that owns it.
pub fn decide(
    record: &Snapshot,
    login: &Login,
    id: &str,
    option: &str,
    at: Timestamp,
) -> anyhow::Result<NewChange> {
    let path = format!("decisions/{id}.yaml");
    let text = record
        .files
        .get(&path)
        .with_context(|| format!("{path} is not on main"))?;
    let mut decision: Decision = from_yaml(&String::from_utf8_lossy(text)).map_err(|errors| {
        let lines: Vec<String> = errors.iter().map(ToString::to_string).collect();
        anyhow!("{path} does not read: {}", lines.join("; "))
    })?;
    let charter = charter(record)?;
    if decision.cluster != charter.cluster {
        bail!(
            "{id} is a decision of {}, not of {}",
            decision.cluster,
            charter.cluster
        );
    }
    may(charter, &decision.owner, login, &format!("answer {id}"))?;
    if let Some(answer) = &decision.answer {
        bail!(
            "{id} is answered already: {} by {}",
            answer.option,
            answer.by
        );
    }
    if let Some(withdrawn) = &decision.withdrawn {
        bail!("{id} is withdrawn: {}", withdrawn.why);
    }
    let Some(chosen) = decision.options.iter().find(|o| o.id.as_str() == option) else {
        let options: Vec<&str> = decision.options.iter().map(|o| o.id.as_str()).collect();
        bail!("{id} has no option {option}; it has {}", options.join(", "));
    };
    let summary = chosen.summary.clone();
    decision.answer = Some(Answer {
        option: Name::new(option).map_err(|e| anyhow!("{e}"))?,
        by: login.clone(),
        at,
    });
    let yaml = serde_saphyr::to_string(&decision).context("writing the answer")?;
    Ok(NewChange {
        branch: format!("decide/{id}/{login}"),
        title: format!("Decide {id}: {option}"),
        body: format!(
            "{login} answers \"{}\": {option}, {summary}",
            decision.question
        ),
        files: [(path, Some(yaml.into_bytes()))].into(),
    })
}

/// What a pin keeps.
#[derive(Debug, Clone)]
pub struct PinTo {
    pub component: String,
    pub version: String,
    pub until: Option<String>,
    pub reason: Option<String>,
}

impl PinTo {
    /// Where it keeps the component: "at 1.4 until 2027-01-31".
    pub fn at(&self) -> String {
        pinned_at(&self.version, self.until.as_deref())
    }
}

fn pinned_at(version: &str, until: Option<&str>) -> String {
    match until {
        Some(until) => format!("at {version} until {until}"),
        None => format!("at {version}"),
    }
}

/// Where a charter's text pins a component, in the same words.
pub(crate) fn pinned(text: &str, component: &str) -> Option<String> {
    let charter = parsed(text).ok()?;
    let pin = charter
        .pins
        .iter()
        .find(|p| p.component.as_str() == component)?;
    let until = pin.until.as_ref().map(ToString::to_string);
    Some(pinned_at(&pin.version, until.as_deref()))
}

fn parsed(text: &str) -> anyhow::Result<Charter> {
    from_yaml(text).map_err(|errors| {
        let lines: Vec<String> = errors.iter().map(ToString::to_string).collect();
        anyhow!("the charter would not read: {}", lines.join("; "))
    })
}

/// The charter's text with its state set.
pub fn with_state(text: &str, state: &str) -> anyhow::Result<String> {
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    if let Some(line) = lines.iter_mut().find(|l| l.starts_with("state:")) {
        *line = format!("state: {state}");
    } else {
        let after = lines
            .iter()
            .position(|l| l.starts_with("cluster:"))
            .context("the charter names no cluster")?;
        lines.insert(after + 1, format!("state: {state}"));
    }
    Ok(lines.join("\n") + "\n")
}

/// The charter's text with a pin for the component added.
pub fn with_pin(text: &str, pin: &PinTo) -> anyhow::Result<String> {
    let charter: Charter = parsed(text)?;
    if let Some(at) = pinned(text, &pin.component) {
        bail!(
            "{} is pinned {at}, not {}: change or delete that pin in charter/{}.yaml first",
            pin.component,
            pin.at(),
            charter.cluster
        );
    }
    let mut fields = vec![
        format!("component: {}", pin.component),
        format!("version: {}", serde_json::to_string(&pin.version)?),
    ];
    if let Some(until) = &pin.until {
        fields.push(format!("until: {until}"));
    }
    if let Some(reason) = &pin.reason {
        fields.push(format!("reason: {}", serde_json::to_string(reason)?));
    }
    let entry = format!("  - {{ {} }}", fields.join(", "));
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    match lines.iter().position(|l| l.trim_end() == "pins:") {
        Some(at) => lines.insert(at + 1, entry),
        None => {
            lines.push("pins:".into());
            lines.push(entry);
        }
    }
    Ok(lines.join("\n") + "\n")
}

/// A branch of its own for each change a person opens: the same kind of
/// action again, while the first waits or after it merged, is a pull
/// request of its own.
fn own_branch(kind: &str) -> String {
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    format!("{kind}/{:x}{:08x}", at.as_secs(), at.subsec_nanos())
}

/// What a person's change to a charter comes to.
#[derive(Debug, Clone)]
pub enum Edit {
    /// The record says so already, in these words: nothing is opened.
    Already(String),
    /// The pull request that makes it so.
    Change(NewChange),
}

impl Edit {
    /// The pull request, for a caller that knows the record does not say so
    /// yet.
    pub fn change(self) -> anyhow::Result<NewChange> {
        match self {
            Self::Change(change) => Ok(change),
            Self::Already(so) => bail!(so),
        }
    }
}

/// A change to the cluster's charter, which only ops make. `kind` starts the
/// branch, which carries the person's name: who asks for the same again,
/// while the first request waits, meets that one. `already` says, from the
/// charter on main, that it is so already.
fn charter_change(
    record: &Snapshot,
    login: &Login,
    kind: &str,
    title: String,
    already: impl Fn(&Charter) -> Option<String>,
    edit: impl Fn(&str) -> anyhow::Result<String>,
) -> anyhow::Result<Edit> {
    let charter = charter(record)?;
    may(charter, &Crew::Ops, login, &title.to_lowercase())?;
    if let Some(so) = already(charter) {
        return Ok(Edit::Already(so));
    }
    let path = format!("charter/{}.yaml", charter.cluster);
    let text = record
        .files
        .get(&path)
        .with_context(|| format!("{path} is not on main"))?;
    let changed = edit(&String::from_utf8_lossy(text))?;
    parsed(&changed)?;
    Ok(Edit::Change(NewChange {
        branch: format!("{kind}/{login}"),
        title: title.clone(),
        body: format!(
            "{login} changes the charter of {}: {title}.",
            charter.cluster
        ),
        files: [(path, Some(changed.into_bytes()))].into(),
    }))
}

/// Pin a component at a version.
pub fn pin(record: &Snapshot, login: &Login, pin: &PinTo) -> anyhow::Result<Edit> {
    let cluster = &charter(record)?.cluster;
    let already = |charter: &Charter| {
        let there = charter
            .pins
            .iter()
            .find(|p| p.component.as_str() == pin.component)?;
        let until = there.until.as_ref().map(ToString::to_string);
        (there.version == pin.version && until == pin.until)
            .then(|| format!("{} is pinned {} already.", pin.component, pin.at()))
    };
    charter_change(
        record,
        login,
        &format!("pin/{cluster}/{}", pin.component),
        format!("Pin {} {}", pin.component, pin.at()),
        already,
        |text| with_pin(text, pin),
    )
}

/// Hold the cluster: Tenir makes no change until it is released.
pub fn hold(record: &Snapshot, login: &Login) -> anyhow::Result<Edit> {
    let cluster = &charter(record)?.cluster;
    charter_change(
        record,
        login,
        &format!("hold/{cluster}"),
        format!("Hold {cluster}"),
        |charter| {
            charter
                .is_held()
                .then(|| format!("Tenir is held on {cluster} already."))
        },
        |text| with_state(text, "held"),
    )
}

/// Release a held cluster.
pub fn release(record: &Snapshot, login: &Login) -> anyhow::Result<Edit> {
    let cluster = &charter(record)?.cluster;
    charter_change(
        record,
        login,
        &format!("release/{cluster}"),
        format!("Release {cluster}"),
        |charter| {
            (!charter.is_held())
                .then(|| format!("Tenir is not held on {cluster}, so there is nothing to release."))
        },
        |text| with_state(text, "active"),
    )
}

/// Retire a workload: its files go, in its team member's name.
pub fn retire(
    record: &Snapshot,
    login: &Login,
    workload: &WorkloadRef,
) -> anyhow::Result<NewChange> {
    may(
        charter(record)?,
        &Crew::Team(workload.team.clone()),
        login,
        &format!("retire {workload}"),
    )?;
    retirement(
        record,
        workload,
        format!("retire/{}/{}/{login}", workload.team, workload.name),
        &format!("{login} retires {workload}"),
    )
}

/// Whether a platform of the record places an agent of this workload that
/// serves its callers: an entry that is no trial's draft and is past its
/// first trial. Tenir cannot yet take such an agent off the platform when
/// its files go, whatever type its file has by then. An agent still tried
/// before it serves, or one accepted and not placed, is not one: the first
/// comes off at once, the second has nothing placed.
pub fn serves_placed(record: &Snapshot, workload: &WorkloadRef) -> bool {
    record.platforms.values().any(|platform| {
        platform
            .agents
            .iter()
            .any(|a| a.workload == *workload && a.trial.is_none() && !a.trying)
    })
}

/// Whether the workload is an agent: its file says so, or a platform of the
/// record places an entry of it.
pub fn is_agent(record: &Snapshot, workload: &WorkloadRef) -> bool {
    record
        .workloads
        .get(workload)
        .is_some_and(|dir| match dir.workload.workload_type {
            WorkloadType::Agent => true,
            WorkloadType::Task | WorkloadType::Model | WorkloadType::Service => false,
        })
        || record
            .platforms
            .values()
            .any(|p| p.agents.iter().any(|a| a.workload == *workload))
}

/// The retirement of a workload, on `branch`, without asking the charter
/// who may: for Tenir's own pull request, which a person the charter names
/// still approves. `who` says who retires it, in the pull request's words.
pub fn retirement(
    record: &Snapshot,
    workload: &WorkloadRef,
    branch: String,
    who: &str,
) -> anyhow::Result<NewChange> {
    let dir = format!("workloads/{}/{}/", workload.team, workload.name);
    let paths: Vec<String> = record
        .files
        .keys()
        .filter(|p| p.starts_with(&dir))
        .cloned()
        .collect();
    if paths.is_empty() {
        bail!("{workload} is not on main: it is retired already, or was never accepted");
    }
    let body = if serves_placed(record, workload) {
        format!(
            "{who}: this deletes the workload's files, but Tenir cannot yet take a placed agent that serves its callers off the platform. Once this merges, the agent stays placed and keeps serving its callers, and its status says that its removal waits for retiring to be built."
        )
    } else if is_model(record, workload) && placed(record, workload).is_none() {
        format!("{who}: this deletes the model's files from the record.")
    } else {
        format!("{who}: Tenir takes it off the platform once this merges.")
    };
    Ok(NewChange {
        branch,
        title: format!("Retire {workload}"),
        body,
        files: paths.into_iter().map(|p| (p, None)).collect(),
    })
}

/// A new version of a kept workload: its image, in its team member's name.
/// Tenir proves it beside the running version before it runs.
pub fn new_version(
    record: &Snapshot,
    login: &Login,
    workload: &WorkloadRef,
    image: &str,
) -> anyhow::Result<NewChange> {
    may(
        charter(record)?,
        &Crew::Team(workload.team.clone()),
        login,
        &format!("change {workload}"),
    )?;
    version(
        record,
        workload,
        image,
        own_branch(&format!(
            "version/{}/{}/{login}",
            workload.team, workload.name
        )),
        &format!("{login} moves {workload} to `{image}`"),
    )
}

/// A new version of a workload, on `branch`, without asking the charter who
/// may: for Tenir's own pull request, which a person the charter names still
/// approves. `what` says who moves it where, in the pull request's words.
pub fn version(
    record: &Snapshot,
    workload: &WorkloadRef,
    image: &str,
    branch: String,
    what: &str,
) -> anyhow::Result<NewChange> {
    let path = format!(
        "workloads/{}/{}/workload.yaml",
        workload.team, workload.name
    );
    let text = record
        .files
        .get(&path)
        .with_context(|| format!("{path} is not on main"))?;
    // The owner's file stays as they wrote it, but for its image.
    let text = String::from_utf8_lossy(text);
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let at = lines
        .iter()
        .position(|l| l.starts_with("image:"))
        .with_context(|| format!("{path} names no image"))?;
    // A long reference can stand on the lines after the key, indented, as
    // Tenir's own drafts write it: those lines are the old image too.
    let mut end = at + 1;
    while lines.get(end).is_some_and(|l| l.starts_with([' ', '\t'])) {
        end += 1;
    }
    lines.splice(at..end, [format!("image: {image}")]);
    let changed = lines.join("\n") + "\n";
    let _: Workload = from_yaml(&changed).map_err(|errors| {
        let lines: Vec<String> = errors.iter().map(ToString::to_string).collect();
        anyhow!("the workload file would not read: {}", lines.join("; "))
    })?;
    Ok(NewChange {
        branch,
        title: format!("A new version of {workload}"),
        body: format!("{what}. Tenir proves it beside the running version first."),
        files: [(path, Some(changed.into_bytes()))].into(),
    })
}
