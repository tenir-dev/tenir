// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The clusters this machine knows, and which one a command means.
//!
//! `context.json`, beside the sign-in, is the cluster that a command goes to
//! when nothing says another: the current one. The others come from what
//! `tenir onboard` keeps for each cluster, `onboard/<cluster>.json`, and from
//! `clusters/<cluster>.json`, where `tenir use` leaves a context that no
//! onboarding on this machine gives. So a machine that an earlier release
//! set up knows its clusters without a change to any file, and an earlier
//! release goes on reading `context.json` as it always did.

use std::path::PathBuf;

use anyhow::{Context as _, bail};

use super::login::{self, Context};
use super::onboard::KnownState;

/// One cluster this machine knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Known {
    /// Its name, unless only its charter says it: a context written by hand,
    /// or by a release that kept no name.
    pub cluster: Option<String>,
    pub context: Context,
    /// When `tenir onboard down` took Tenir off it.
    pub taken_off: Option<jiff::Timestamp>,
    /// Whether an onboarding on this machine gives the same context.
    from_onboarding: bool,
}

impl Known {
    /// What a person calls it: its name, or its record.
    pub fn words(&self) -> String {
        match (&self.cluster, &self.context.record) {
            (Some(cluster), _) => cluster.clone(),
            (None, Some(record)) => format!("the cluster of {record}"),
            (None, None) => "a cluster with no name".to_owned(),
        }
    }

    fn client_id(&self) -> Option<&str> {
        self.context.client_id.as_deref()
    }
}

/// The clusters this machine knows, the current one first.
#[derive(Debug, Clone, Default)]
pub struct Clusters {
    current: Option<Known>,
    others: Vec<Known>,
    /// The onboardings that could not be read, and why.
    unread: Vec<(String, String)>,
}

/// Whether `state` is the onboarding that `context` was written from.
fn is_of(context: &Context, state: &KnownState) -> bool {
    match &context.cluster {
        Some(cluster) => *cluster == state.cluster,
        None => {
            context.record.is_some()
                && context.record == state.context.record
                && (context.client_id.is_none() || context.client_id == state.context.client_id)
        }
    }
}

fn same_keeper(one: &Context, other: &Context) -> bool {
    match (&one.keeper, &other.keeper) {
        (Some(one), Some(other)) => one.is(other),
        (None, None) => true,
        _ => false,
    }
}

impl Clusters {
    pub fn read() -> anyhow::Result<Self> {
        let current = login::context()?;
        let (states, unread) = super::onboard::known_states()?;
        Self::from(current, states, kept()?, unread)
    }

    /// As [`Self::read`]; for a command line that says all of it itself,
    /// what cannot be read here is as nothing: automation may have no home.
    pub fn read_unless(all_is_said: bool) -> anyhow::Result<Self> {
        match Self::read() {
            Err(_) if all_is_said => Ok(Self::default()),
            read => read,
        }
    }

    fn from(
        current: Option<Context>,
        mut states: Vec<KnownState>,
        kept: Vec<(String, Context)>,
        unread: Vec<(String, String)>,
    ) -> anyhow::Result<Self> {
        let current = current.map(|mut context| {
            // Two onboardings may share a record and its app: the keeper
            // then tells them apart.
            let mut own: Vec<usize> = (0..states.len())
                .filter(|i| is_of(&context, &states[*i]))
                .collect();
            if own.len() > 1 {
                own.retain(|i| same_keeper(&states[*i].context, &context));
            }
            match own.as_slice() {
                [one] => {
                    let state = states.remove(*one);
                    context.cluster = Some(state.cluster.clone());
                    // An earlier release cleared the keeper of whichever
                    // cluster was current when it took Tenir off another.
                    // And it kept no kubeconfig beside the keeper.
                    if context.keeper.is_none() || same_keeper(&state.context, &context) {
                        context.keeper.clone_from(&state.context.keeper);
                    }
                    Known {
                        cluster: Some(state.cluster),
                        from_onboarding: context == state.context,
                        context,
                        taken_off: state.taken_off,
                    }
                }
                _ => Known {
                    cluster: context.cluster.clone(),
                    context,
                    taken_off: None,
                    from_onboarding: false,
                },
            }
        });
        let mut others: Vec<Known> = states
            .into_iter()
            .map(|state| Known {
                cluster: Some(state.cluster),
                context: state.context,
                taken_off: state.taken_off,
                from_onboarding: true,
            })
            .collect();
        for (cluster, context) in kept {
            let is_current = current
                .as_ref()
                .is_some_and(|c| c.cluster.as_deref() == Some(cluster.as_str()));
            if is_current {
                continue;
            }
            match others
                .iter_mut()
                .find(|k| k.cluster.as_deref() == Some(cluster.as_str()))
            {
                // What `tenir use` left is what the person last had, but an
                // onboarding knows whether Tenir is still there.
                Some(known) => {
                    let keeper = match known.taken_off {
                        Some(_) => None,
                        None => context.keeper.or(known.context.keeper.take()),
                    };
                    known.context = Context { keeper, ..context };
                    known.from_onboarding = false;
                }
                None => others.push(Known {
                    cluster: Some(cluster),
                    context,
                    taken_off: None,
                    from_onboarding: false,
                }),
            }
        }
        others.sort_by(|a, b| a.cluster.cmp(&b.cluster));
        Ok(Self {
            current,
            others,
            unread,
        })
    }

    /// The cluster a command goes to when nothing says another.
    pub fn current(&self) -> Option<&Known> {
        self.current.as_ref()
    }

    pub fn is_current(&self, cluster: &str) -> bool {
        self.current().and_then(|c| c.cluster.as_deref()) == Some(cluster)
    }

    /// Every one, the current one first.
    pub fn all(&self) -> impl Iterator<Item = &Known> {
        self.current.iter().chain(&self.others)
    }

    pub fn find(&self, cluster: &str) -> Option<&Known> {
        self.all().find(|k| k.cluster.as_deref() == Some(cluster))
    }

    /// The cluster named, or which ones there are.
    pub fn named(&self, cluster: &str) -> anyhow::Result<&Known> {
        if let Some(known) = self.find(cluster) {
            return Ok(known);
        }
        if let Some((_, why)) = self.unread.iter().find(|(name, _)| name == cluster) {
            bail!("{why}");
        }
        bail!(
            "this machine does not know the cluster {cluster}: {}",
            self.names()
        )
    }

    /// The ones it knows, in words.
    pub fn names(&self) -> String {
        let names: Vec<String> = self.all().map(Known::words).collect();
        match names.as_slice() {
            [] => "it knows none yet, and tenir onboard sets one up".to_owned(),
            [one] => format!("it knows {one}"),
            [most @ .., last] => format!("it knows {} and {last}", most.join(", ")),
        }
    }

    /// The cluster whose record is `repository`: the current one when it is
    /// that one's, else the only other.
    pub fn of_record(&self, repository: &str) -> Option<&Known> {
        let is_its = |k: &&Known| {
            let record = k.context.record.as_deref();
            record.is_some_and(|r| r.eq_ignore_ascii_case(repository))
        };
        let mut found = self.all().filter(is_its);
        let first = found.next()?;
        // Two clusters of one record share its apps, so that either gives
        // the same sign-in.
        let same = found.all(|k| k.client_id() == first.client_id());
        let current = self.current().is_some_and(|c| std::ptr::eq(c, first));
        (same || current).then_some(first)
    }

    /// The Client ID that made `client_id`'s sign-ins, with the file of its
    /// secret.
    pub fn secret_file(&self, client_id: &str) -> Option<&PathBuf> {
        self.all()
            .filter(|k| k.client_id() == Some(client_id))
            .find_map(|k| k.context.client_secret_file.as_ref())
    }

    /// Whether the app is one of a cluster this machine knows.
    pub fn knows_app(&self, client_id: &str) -> bool {
        self.all().any(|k| k.client_id() == Some(client_id))
    }
}

/// The folder of the contexts that `tenir use` left and no onboarding gives.
fn kept_dir() -> anyhow::Result<PathBuf> {
    Ok(login::path()?.with_file_name("clusters"))
}

fn kept() -> anyhow::Result<Vec<(String, Context)>> {
    let dir = kept_dir()?;
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", dir.display())),
    };
    let mut kept = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name().into_string().unwrap_or_default();
        let Some(cluster) = name.strip_suffix(".json").filter(|n| !n.starts_with('.')) else {
            continue;
        };
        let path = entry.path();
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        let context =
            serde_json::from_str(&text).with_context(|| format!("reading {}", path.display()))?;
        kept.push((cluster.to_owned(), context));
    }
    Ok(kept)
}

/// Makes `cluster` the current one: the one a command goes to when nothing
/// says another. The one that was current stays known, and each cluster
/// keeps its own sign-in.
pub fn make_current(cluster: &str) -> anyhow::Result<Moved> {
    let _held = login::held()?;
    let clusters = Clusters::read()?;
    let to = clusters.named(cluster)?.clone();
    if clusters.is_current(cluster) {
        return Ok(Moved { to, from: None });
    }
    let from = clusters.current().cloned();
    let mut back = None;
    if let Some(was) = &from {
        back = Some(match &was.cluster {
            Some(name) => {
                if !was.from_onboarding {
                    let dir = kept_dir()?;
                    super::onboard::private_dir(&dir)?;
                    login::write_private(&dir.join(format!("{name}.json")), &was.context)?;
                }
                Back::Use(name.clone())
            }
            None => {
                let name = was.context.record.as_deref().unwrap_or("unnamed");
                let path = login::path()?
                    .with_file_name(format!("context-{}.json", name.replace('/', "-")));
                login::write_private(&path, &was.context)?;
                Back::File(path)
            }
        });
    }
    login::keep_current(&to.context)?;
    let left = kept_dir()?.join(format!("{cluster}.json"));
    match std::fs::remove_file(&left) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(e).with_context(|| format!("removing {}", left.display()));
        }
        _ => {}
    }
    Ok(Moved {
        to,
        from: from.zip(back),
    })
}

/// Keeps what an onboarding made for its cluster: as the current cluster
/// when there is none, or when it is that one. Another cluster that is
/// current stays so, and what to say of it comes back.
pub fn onboarded(context: &Context) -> anyhow::Result<Option<Beside>> {
    let _held = login::held()?;
    let cluster = context
        .cluster
        .as_deref()
        .context("an onboarding names its cluster")?;
    let beside = beside(cluster)?;
    if beside.is_none() {
        login::keep_current(context)?;
    } else {
        // What the onboarding keeps counts from here on.
        let _ = std::fs::remove_file(kept_dir()?.join(format!("{cluster}.json")));
    }
    Ok(beside)
}

/// That a command which names no cluster goes to another one than
/// `cluster`, which this machine knows too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Beside {
    cluster: String,
    /// The current one, and its name for `tenir use`.
    current: String,
    named: Option<String>,
}

pub fn beside(cluster: &str) -> anyhow::Result<Option<Beside>> {
    let clusters = Clusters::read()?;
    Ok(clusters
        .current()
        .filter(|c| c.cluster.as_deref() != Some(cluster))
        .map(|c| Beside {
            cluster: cluster.to_owned(),
            current: c.words(),
            named: c.cluster.clone(),
        }))
}

impl Beside {
    /// What a person reads of it, a line each.
    pub fn lines(&self) -> Vec<String> {
        let Self {
            cluster,
            current,
            named,
        } = self;
        let back = named
            .as_ref()
            .map(|was| format!(" To go back: tenir use {was}."))
            .unwrap_or_default();
        vec![
            format!(
                "A command that names no cluster still goes to {current}. For {cluster}, name it: tenir status --cluster {cluster}."
            ),
            format!("To make {cluster} that one: tenir use {cluster}.{back}"),
        ]
    }
}

/// What [`make_current`] did.
pub struct Moved {
    pub to: Known,
    /// The one that was current, and the way back to it; `None` when nothing
    /// moved.
    pub from: Option<(Known, Back)>,
}

/// The way back to the cluster that was current.
pub enum Back {
    Use(String),
    /// The file its context is kept in, when this machine knows no name for
    /// its cluster.
    File(PathBuf),
}

/// ` --cluster <name>` for a command to copy that is about `cluster`, unless
/// it goes there without it.
pub fn flag_for(cluster: Option<&str>) -> String {
    let Some(cluster) = cluster else {
        return String::new();
    };
    let goes_there = match Clusters::read() {
        Ok(clusters) => match clusters.current() {
            // The shell's variables may lead elsewhere.
            Some(current) if current.cluster.as_deref() == Some(cluster) => {
                let record = variable(super::on::RECORD);
                let same = |r: &String| current.context.record.as_ref() == Some(r);
                record.as_ref().is_none_or(same)
                    && (clusters.others.is_empty() || variable(super::reach::KEEPER).is_none())
            }
            // One that this machine does not know is named too, so that the
            // command stops where the current one is another.
            Some(current) => current.cluster.is_none() && clusters.others.is_empty(),
            None => clusters.find(cluster).is_none(),
        },
        Err(_) => true,
    };
    if goes_there {
        String::new()
    } else {
        format!(" --cluster {cluster}")
    }
}

/// The name of the current cluster, once its charter or its keeper said it:
/// a context from before clusters had names here takes it.
pub fn learned(cluster: &str) {
    let named = || -> anyhow::Result<()> {
        let _held = login::held()?;
        let clusters = Clusters::read()?;
        let unnamed = clusters.current().is_some_and(|c| c.cluster.is_none());
        if unnamed
            && clusters.find(cluster).is_none()
            && let Some(mut context) = login::context()?
        {
            context.cluster = Some(cluster.to_owned());
            login::save_context(&context)?;
        }
        Ok(())
    };
    // It only names what works without a name.
    let _ = named();
}

#[derive(Debug, clap::Args)]
pub struct Use {
    /// The cluster, by its name in the record. tenir whoami lists the ones
    /// this machine knows.
    pub cluster: String,
}

pub fn use_cluster(args: &Use) -> anyhow::Result<std::process::ExitCode> {
    let moved = make_current(&args.cluster)?;
    let cluster = &args.cluster;
    let on = moved
        .to
        .context
        .record
        .as_deref()
        .map(|r| format!(", with the record {r}"))
        .unwrap_or_default();
    match moved.from {
        None if moved.to.cluster.is_some() => {
            println!("A command that names no cluster goes to {cluster} now{on}.");
        }
        None => {}
        Some((_, Back::Use(was))) => println!(
            "A command that names no cluster goes to {cluster} now{on}.\nTo go back: tenir use {was}"
        ),
        Some((_, Back::File(file))) => println!(
            "A command that names no cluster goes to {cluster} now{on}.\nThe context before it named no cluster, and is kept in {}. To go back: mv {} {}",
            file.display(),
            super::snapshot_storage::shell_word(&file.display().to_string()),
            super::snapshot_storage::shell_word(&login::context_path()?.display().to_string()),
        ),
    }
    for line in variables() {
        eprintln!("{line}");
    }
    Ok(std::process::ExitCode::SUCCESS)
}

/// The value of a variable that names a record or a keeper; one that is
/// empty is as one that is not set.
pub fn variable(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

/// What the variables of this shell change of where a command goes, a line
/// each.
pub fn variables() -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(record) = variable(super::on::RECORD) {
        lines.push(format!(
            "{} is set in this shell: a command that acts on a record goes to {record}, unless it names another.",
            super::on::RECORD
        ));
    }
    if let Some(keeper) = variable(super::reach::KEEPER) {
        lines.push(format!(
            "{} is set in this shell: tenir status, run and runs go to {keeper}, unless they name another.",
            super::reach::KEEPER
        ));
    }
    if let Some(app) = variable(super::accept::VERIFY_APP) {
        lines.push(format!(
            "{} is set in this shell: tenir accept counts the checks of the app {app}, unless --cluster names the cluster.",
            super::accept::VERIFY_APP
        ));
    }
    lines
}
