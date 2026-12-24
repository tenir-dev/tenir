// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Fetching a model's files into its volume. It is what `tenir model-fetch`
//! does in the Job of [`tenir_packs::render::model_fetch::fetch_job`], whose
//! comment says step by step what that is.
//!
//! Each file is written beside the others, in a folder of its own, until its
//! size and its hash are those that the hub lists. Only then does it get its
//! name. So a try that is cut leaves whole files, which the next one keeps,
//! and parts, which it goes on with. Two tries can run at once: the later one
//! goes on, and the other ends as [`Kind::Overtaken`] once it sees that.
//!
//! What it says for the keeper is in [`Progress`] and [`Failed`].

mod report;
#[cfg(test)]
mod tests;
mod volume;

use std::collections::{BTreeSet, HashSet};
use std::io::ErrorKind;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tenir_packs::render::model::{FETCHED_FILES, checkpoint_folder};
use tenir_packs::render::model_fetch::{FETCH_DEADLINE_SECONDS, is_checkpoint_folder};
use tenir_record::values::ModelSource;
use tokio::sync::Mutex;
use tokio::task::JoinSet;
use tokio::time::MissedTickBehavior;

use super::hub::{Hub, NotUsable, Patience};
use super::inspect::{INDEX, INDEX_BYTES_MAX, chosen_weights, refusal};
use super::refusal::Refusal;
use super::source::{File, Hash, Source as _, SourceError};
use crate::draft::shown;

pub use report::{EXIT_NOT_AGAIN, EXIT_STOPPED, EXIT_TRY_AGAIN, Failed, Kind, Progress};
use volume::{Broke, Folder, Part, Standing};

/// How many files come at once.
const AT_ONCE: usize = 4;
/// How much of a file is held before it is written.
const WRITE_BYTES: usize = 1 << 20;
/// How often the log says how far the fetch is, at most, and how often a try
/// looks whether another one has started since.
const SAY_EVERY: Duration = Duration::from_secs(10);
/// A wait that the hub asks for ends this long before the Job's time does, so
/// that the fetch can still say why it failed. A try knows no other start of
/// the Job than its own, so this holds for the first one. The Job can end
/// another in the middle of its wait, which then says that it was stopped.
const LAST_WORDS: Duration = Duration::from_secs(60);

/// What a fetch is told, as the arguments of its Job say it.
#[derive(Debug, Clone, Copy)]
pub struct Asked<'a> {
    /// Where the model is: a [`ModelSource`] with its commit.
    pub source: &'a str,
    /// The folder to fetch into.
    pub into: &'a str,
    /// The names of the volume's folders that stay.
    pub keep: &'a [String],
    /// Where the volume is mounted.
    pub volume: &'a Path,
    /// The token of the hub, when the files ask for one.
    pub token: Option<&'a str>,
}

/// Fetches the files. `say` gets each line of the log but the last one of a
/// fetch that failed, which is [`Failed::line`].
pub async fn fetch(asked: Asked<'_>, say: impl Fn(&str)) -> Result<(), Failed> {
    fetch_from(asked, |hub| hub, SAY_EVERY, say).await
}

/// `hub` can put a stand-in in the hub's place.
async fn fetch_from(
    asked: Asked<'_>,
    hub: impl FnOnce(Hub) -> Hub,
    say_every: Duration,
    say: impl Fn(&str),
) -> Result<(), Failed> {
    let wait_until = Instant::now() + Duration::from_secs(FETCH_DEADLINE_SECONDS) - LAST_WORDS;
    let Checked {
        repository,
        commit,
        folder,
        keep,
    } = Checked::of(&asked)?;

    let volume = asked.volume.to_owned();
    let gone = on_volume(asked.volume, move || volume::clear(&volume, &keep)).await?;
    for (name, broke) in gone {
        match broke {
            None => say(&format!(
                "removed the files of {name}, which no version has"
            )),
            Some(broke) => say(&format!(
                "could not remove all the files of {name}, which no version has: {}",
                broke.error
            )),
        }
    }
    let into = folder.clone();
    if on_volume(asked.volume, move || into.is_done()).await? {
        blocking(move || folder.tidy()).await;
        say(&format!("every file is in {} already", asked.into));
        return Ok(());
    }

    let source = hub(Hub::new(&repository, asked.token)
        .map_err(no_hub)?
        .patient(Patience::long(wait_until)));
    let wanted = wanted(&source, &commit).await?;
    let fetching = Fetching {
        hub: source,
        commit,
        folder: folder.clone(),
        volume: asked.volume.to_owned(),
        there: AtomicU64::new(0),
        total: wanted.iter().fold(0, |sum, f| sum.saturating_add(f.size)),
        opening: Mutex::new(()),
    };
    let this = folder.clone();
    let begun = fetching.blocking(move || this.begin()).await;
    let has_begun = begun.is_ok();
    let ended = match begun {
        Ok(()) => fetching.run(wanted, say_every, &say).await,
        Err(failed) => Err(failed),
    };
    // What another try did on the volume can look like a fault of it here.
    if let Err(failed) = ended {
        let of = folder.clone();
        match blocking(move || of.standing()).await {
            Ok(Standing::Done) => {}
            Ok(Standing::Overtaken) if has_begun => return Err(overtaken()),
            _ => return Err(failed),
        }
    }
    blocking(move || folder.tidy()).await;
    say(&format!("every file is in {} now", asked.into));
    Ok(())
}

/// What a fetch was told, once nothing speaks against it.
struct Checked {
    /// The model's full name on the hub.
    repository: String,
    commit: String,
    folder: Folder,
    keep: BTreeSet<String>,
}

impl Checked {
    fn of(asked: &Asked<'_>) -> Result<Self, Failed> {
        let arguments = |why| Failed::new(Kind::Arguments, why);
        let volume = asked.volume.display();
        if let Some(other) = asked.keep.iter().find(|k| !is_checkpoint_folder(k)) {
            return Err(arguments(format!(
                "{} is no folder that Tenir fetches into: write 12 characters of a commit or of a SHA-256 after --keep",
                shown(other)
            )));
        }
        let folder = asked
            .into
            .strip_prefix(&format!("{volume}/"))
            .filter(|folder| is_checkpoint_folder(folder))
            .ok_or_else(|| {
                arguments(format!(
                    "{} is no folder that Tenir fetches into: write {volume}/ and 12 characters of a commit or of a SHA-256 after --into",
                    shown(asked.into)
                ))
            })?;
        let keep: BTreeSet<String> = asked.keep.iter().cloned().collect();
        if !keep.contains(folder) {
            return Err(arguments(format!(
                "the fetch would go into {folder}, which it is not told to keep: name it after a --keep too"
            )));
        }
        let of_source = |why| Failed::new(Kind::Source, why);
        let source = ModelSource::parse(asked.source).map_err(of_source)?;
        let Some(named) = source.as_str().strip_prefix("hf://") else {
            return Err(of_source(format!(
                "Tenir fetches models from Hugging Face alone so far, and {} is not there: declare the model as hf://owner/model with its full commit",
                shown(source.as_str())
            )));
        };
        if let Some(why) = source.unpinned() {
            return Err(of_source(format!("{} {why}", shown(source.as_str()))));
        }
        let (repository, commit) = named.split_once(':').unwrap_or((named, ""));
        if checkpoint_folder(&source).as_deref() != Some(folder) {
            return Err(arguments(format!(
                "the files of {} do not go into {folder}: name the first 12 characters of its commit after --into",
                shown(source.as_str())
            )));
        }
        Ok(Self {
            repository: repository.to_owned(),
            commit: commit.to_owned(),
            folder: Folder::new(asked.volume, folder),
            keep,
        })
    }
}

/// The files to fetch: those of [`FETCHED_FILES`], and of the weights only the
/// ones that the model was judged by and is served from.
async fn wanted(hub: &Hub, commit: &str) -> Result<Vec<File>, Failed> {
    let failed = |e| failed_at_source(hub, commit, "list of files", e);
    let files = hub.files(commit).await.map_err(failed)?;
    let index = if let Some(listed) = files.iter().find(|f| f.path == INDEX) {
        let json = hub.read(commit, listed, INDEX_BYTES_MAX).await;
        Some(json.map_err(|e| failed_at_source(hub, commit, INDEX, e))?)
    } else {
        None
    };
    let weights = chosen_weights(hub.name(), &files, index.as_deref())?;
    let weights: HashSet<&str> = weights.files.iter().map(|(f, _)| f.path.as_str()).collect();
    let wanted: Vec<File> = files
        .iter()
        .filter(|f| {
            is_fetched(&f.path)
                && (!f.path.ends_with(".safetensors") || weights.contains(f.path.as_str()))
        })
        .cloned()
        .collect();
    if let Some(other) = wanted.iter().find(|f| !Folder::holds(&f.path)) {
        return Err(Failed::new(
            Kind::Unusable,
            format!(
                "{} has a file named {}, which leads out of the folder it would be fetched into: choose another version of the model",
                shown(hub.name()),
                shown(&other.path)
            ),
        ));
    }
    Ok(wanted)
}

/// Whether [`FETCHED_FILES`] names the file: its `*` stands for any text, a
/// folder's name too.
fn is_fetched(path: &str) -> bool {
    FETCHED_FILES.iter().any(|named| {
        named
            .strip_prefix('*')
            .map_or(path == *named, |end| path.ends_with(end))
    })
}

/// A fetch under way.
struct Fetching {
    hub: Hub,
    commit: String,
    folder: Folder,
    volume: std::path::PathBuf,
    /// The bytes that are in the volume.
    there: AtomicU64,
    total: u64,
    /// Held while a file is opened, so that one copy at a time takes room.
    opening: Mutex<()>,
}

impl Fetching {
    async fn run(
        mut self,
        files: Vec<File>,
        say_every: Duration,
        say: &impl Fn(&str),
    ) -> Result<(), Failed> {
        let mut folder = self.folder.clone();
        let all: Vec<_> = files.iter().map(|f| (f.path.clone(), f.size)).collect();
        let (folder, missing, there) = self
            .blocking(move || {
                folder.go_on()?;
                let (mut missing, mut there) = (Vec::new(), 0u64);
                for file in files {
                    if folder.has(&file.path, file.size)? {
                        folder.forget(&file.path)?;
                        there = there.saturating_add(file.size);
                    } else {
                        let part = folder.has_of(&file.path, file.size)?;
                        there = there.saturating_add(part);
                        missing.push((file, part));
                    }
                }
                Ok((folder, missing, there))
            })
            .await?;
        self.folder = folder;
        self.there = AtomicU64::new(there);
        // Said before hours of fetching, not after.
        if volume::room(&self.volume).is_some_and(|room| room < self.to_come()) {
            return Err(self.full());
        }

        let fetching = Arc::new(self);
        let mut missing = missing.into_iter();
        let mut running = JoinSet::new();
        let mut ticks = tokio::time::interval(say_every);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut said = None;
        loop {
            while running.len() < AT_ONCE
                && let Some((file, part)) = missing.next()
            {
                let fetching = Arc::clone(&fetching);
                running.spawn(async move { fetching.file(&file, part).await });
            }
            tokio::select! {
                biased;
                _ = ticks.tick() => {
                    let progress = fetching.progress();
                    if said != Some(progress) {
                        say(&progress.line());
                        said = Some(progress);
                    }
                    let folder = fetching.folder.clone();
                    match blocking(move || folder.standing()).await {
                        Ok(Standing::Overtaken) => return Err(overtaken()),
                        Ok(Standing::Done) => return Ok(()),
                        // A volume that fails now can be there again in time.
                        Ok(Standing::Newest) | Err(_) => {}
                    }
                }
                ended = running.join_next() => match ended {
                    None => break,
                    Some(Ok(ended)) => ended?,
                    Some(Err(e)) => return Err(Failed::new(
                        Kind::Tenir,
                        format!("Tenir's fetch stopped at a fault of its own ({e}): the next fetch goes on from what is in the volume"),
                    )),
                },
            }
        }
        let folder = fetching.folder.clone();
        fetching.blocking(move || folder.done(&all)).await
    }

    fn progress(&self) -> Progress {
        Progress {
            there: self.there.load(Ordering::Relaxed),
            total: self.total,
        }
    }

    /// What was counted of a file is now other than it was.
    fn count(&self, was: u64, is: u64) {
        // It wraps to the right sum also when it is less.
        self.there
            .fetch_add(is.wrapping_sub(was), Ordering::Relaxed);
    }

    fn to_come(&self) -> u64 {
        let Progress { there, total } = self.progress();
        total.saturating_sub(there)
    }

    fn full(&self) -> Failed {
        full(volume::room(&self.volume), self.to_come(), self.total)
    }

    /// Runs what can wait for the volume.
    async fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> Result<T, Broke> + Send + 'static,
    ) -> Result<T, Failed> {
        blocking(work).await.map_err(|broke| {
            if is_full(&broke) {
                self.full()
            } else {
                failed_on_volume(&self.volume, &broke)
            }
        })
    }

    /// Fetches one file, and once more when what came is not what the hub
    /// lists. `part` is what is counted of it.
    async fn file(&self, file: &File, part: u64) -> Result<(), Failed> {
        for part in [part, 0] {
            if self.try_file(file, part).await? {
                return Ok(());
            }
        }
        Err(Failed::new(
            Kind::Mismatch,
            format!(
                "{} of {} came twice with other content than Hugging Face lists for it: ask ops whether a proxy changes what is downloaded, or choose another version of the model",
                shown(&file.path),
                shown(self.hub.name())
            ),
        ))
    }

    /// Goes on with a file until it is whole. It is false, and nothing is
    /// left of the file, when what came is not what the hub lists.
    async fn try_file(&self, file: &File, counted: u64) -> Result<bool, Failed> {
        let Some(hash) = Hash::of(&file.hash) else {
            let why = SourceError::NoAnswer("a file is listed without its hash".into());
            return Err(self.lost(file, why));
        };
        let (folder, path, size) = (self.folder.clone(), file.path.clone(), file.size);
        let mut part = {
            let _one_at_a_time = self.opening.lock().await;
            let (volume, to_come) = (self.volume.clone(), self.to_come());
            self.blocking(move || {
                let spare = volume::room(&volume).map(|room| room.saturating_sub(to_come));
                folder.open(&path, size, hash, spare)
            })
            .await?
        };
        self.count(counted, part.len());
        let mut patience = self.hub.patience();
        while part.len() < file.size {
            let from = part.len();
            let (now, ended) = self.go_on(file, part).await?;
            part = now;
            match ended {
                Ended::Whole => {}
                Ended::Other => {
                    self.count(part.len(), 0);
                    self.blocking(move || part.discard()).await?;
                    return Ok(false);
                }
                Ended::Cut(why) => {
                    if part.len() > from {
                        patience = self.hub.patience();
                    }
                    patience
                        .wait(why)
                        .await
                        .map_err(|why| self.lost(file, why))?;
                }
            }
        }
        let (folder, path, len) = (self.folder.clone(), file.path.clone(), part.len());
        let matches = self.blocking(move || part.finish(&folder, &path)).await?;
        if !matches {
            self.count(len, 0);
        }
        Ok(matches)
    }

    /// Asks once for what is missing of a file, and writes what comes. Where
    /// the whole file comes instead, what is there already is passed over.
    async fn go_on(&self, file: &File, mut part: Part) -> Result<(Part, Ended), Failed> {
        let missing = file.size - part.len();
        let opened = self
            .hub
            .open(&self.commit, &file.path, part.len(), missing)
            .await;
        let mut body = opened.map_err(|why| self.lost(file, why))?;
        if body.len().is_some_and(|len| len != file.size - body.from) {
            return Ok((part, Ended::Other));
        }
        let mut over = part.len() - body.from;
        let mut came = 0;
        let mut held = Vec::with_capacity(WRITE_BYTES);
        loop {
            let before = held.len();
            let next = body.next(&mut held).await;
            let passed = over.min((held.len() - before) as u64);
            if passed > 0 {
                held.drain(before..before + passed as usize);
                over -= passed;
            }
            came += (held.len() - before) as u64;
            if came > missing {
                return Ok((part, Ended::Other));
            }
            if held.len() >= WRITE_BYTES || !matches!(next, Ok(true)) {
                let len = held.len() as u64;
                (part, held) = self
                    .blocking(move || {
                        part.add(&held)?;
                        held.clear();
                        Ok((part, held))
                    })
                    .await?;
                self.there.fetch_add(len, Ordering::Relaxed);
            }
            let ended = match next {
                Ok(true) => continue,
                Ok(false) if came == missing => Ended::Whole,
                Ok(false) => Ended::Cut(SourceError::NoAnswer("less than the whole file".into())),
                Err(why) => Ended::Cut(why),
            };
            return Ok((part, ended));
        }
    }

    fn lost(&self, file: &File, why: SourceError) -> Failed {
        failed_at_source(&self.hub, &self.commit, &file.path, why)
    }
}

/// How an answer with a file's content ended.
enum Ended {
    Whole,
    /// It was cut. What came before that is kept.
    Cut(SourceError),
    /// It has another size than the hub lists.
    Other,
}

/// Runs what waits for a disk away from what waits for the network.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(work).await {
        Ok(done) => done,
        Err(e) => std::panic::resume_unwind(e.into_panic()),
    }
}

async fn on_volume<T: Send + 'static>(
    volume: &Path,
    work: impl FnOnce() -> Result<T, Broke> + Send + 'static,
) -> Result<T, Failed> {
    blocking(work)
        .await
        .map_err(|broke| failed_on_volume(volume, &broke))
}

fn no_hub(why: NotUsable) -> Failed {
    let kind = match why {
        NotUsable::Name(_) => Kind::Source,
        NotUsable::Token => Kind::TokenRefused,
        NotUsable::Client(_) => Kind::Tenir,
    };
    Failed::new(kind, why.to_string())
}

fn overtaken() -> Failed {
    Failed::new(
        Kind::Overtaken,
        "another try of this fetch has started since, so this one ended: the other goes on with the files",
    )
}

fn is_full(broke: &Broke) -> bool {
    matches!(
        broke.error.kind(),
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded
    )
}

fn failed_on_volume(volume: &Path, broke: &Broke) -> Failed {
    let there = broke.path.strip_prefix(volume).unwrap_or(&broke.path);
    let there = if there.as_os_str().is_empty() {
        "its root folder".to_owned()
    } else {
        shown(&there.display().to_string())
    };
    match broke.error.kind() {
        ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => Failed::new(
            Kind::VolumeClosed,
            format!(
                "the fetch runs as user and group 10001, which may not write to {there} of the volume of the model's files: ask ops to give that user or that group the right to write to the volume"
            ),
        ),
        ErrorKind::NotADirectory | ErrorKind::IsADirectory | ErrorKind::AlreadyExists => {
            Failed::new(
                Kind::InTheWay,
                format!(
                    "something that Tenir did not put there is in the way at {there} of the volume of the model's files: ask ops to remove it"
                ),
            )
        }
        _ => Failed::new(
            Kind::Volume,
            format!(
                "the volume of the model's files failed at {there} ({}): the next fetch goes on from what is there, and if that fails too, ask ops to look at the volume",
                broke.error
            ),
        ),
    }
}

/// Tenths of a GB.
fn gb(tenths: u64) -> String {
    format!("{}.{} GB", tenths / 10, tenths % 10)
}

const TENTH: u64 = 100_000_000;

/// The volume has `room`, and `to_come` of `total` bytes are missing.
fn full(room: Option<u64>, to_come: u64, total: u64) -> Failed {
    let has = room.map_or_else(String::new, |room| {
        format!(" has {} left and", gb(room / TENTH))
    });
    Failed::new(
        Kind::VolumeFull,
        format!(
            "the volume of the model's files{has} is too small: {} of the model's {} are still to come; ask ops for more room on it, or choose a smaller version of the model",
            gb(to_come.div_ceil(TENTH)),
            gb(total.div_ceil(TENTH)),
        ),
    )
}

/// Why the hub did not give `file`.
fn failed_at_source(hub: &Hub, commit: &str, file: &str, why: SourceError) -> Failed {
    let model = shown(hub.name());
    match why {
        SourceError::NoRevision => Failed::new(
            Kind::Gone,
            format!(
                "{model} has no commit {} on Hugging Face any more: declare the model again with a commit from its page",
                shown(commit)
            ),
        ),
        SourceError::NoRepository => Failed::new(
            Kind::Gone,
            format!(
                "Hugging Face no longer shows Tenir {model}, so it was removed, renamed or made private since: declare the model again from a repository that is there, or, if it is private now, ask ops for a token that can read it and declare it again"
            ),
        ),
        SourceError::NoAnswer(detail) => Failed::new(
            Kind::NoAnswer,
            format!(
                "Hugging Face gave no answer about {model} that Tenir can use ({detail}): nothing is wrong with what you declared, and the next fetch goes on from what is in the volume"
            ),
        ),
        SourceError::SlowDown(detail) => Failed::new(
            Kind::SlowDown,
            format!(
                "Hugging Face asks Tenir to slow down, for longer than this fetch can wait ({detail}): nothing is wrong with what you declared, and a later fetch goes on from what is in the volume"
            ),
        ),
        why => refusal(hub, file, why).into(),
    }
}

/// A refusal's own sentence says what to do next.
impl From<Refusal> for Failed {
    fn from(refusal: Refusal) -> Self {
        let kind = match &refusal {
            Refusal::Gated {
                has_token: false, ..
            } => Kind::TokenMissing,
            Refusal::Gated {
                has_token: true, ..
            } => Kind::NoAccess,
            Refusal::TokenRefused { .. } => Kind::TokenRefused,
            Refusal::NoRepository { .. } | Refusal::NoRevision { .. } => Kind::Gone,
            Refusal::NoAnswer { .. } => Kind::NoAnswer,
            Refusal::NotSafetensors { .. }
            | Refusal::NeedsItsCode { .. }
            | Refusal::Unclear { .. }
            | Refusal::TooManyFiles { .. }
            | Refusal::NoGpu { .. }
            | Refusal::DoesNotFit(_)
            | Refusal::PromptTooLong { .. }
            | Refusal::Unreadable { .. } => Kind::Unusable,
        };
        Self::new(kind, refusal.to_string())
    }
}
