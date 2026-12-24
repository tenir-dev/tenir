// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The volume that a model's files are fetched into. Nothing here follows a
//! link, and nothing here is async: each call can wait for a disk.
//!
//! Two tries of one fetch can write at once: a pod on a node that is lost
//! goes on until its node is off, whatever the cluster thinks of it. So no try
//! writes into a file of another one's, and no lock is needed: one on a shared
//! volume can be given to a second try while the first still writes. Under
//! [`PARTS`]:
//!
//! - `try` names the newest try. Each one puts its own name there before it
//!   touches anything else, and those before it end once they see it.
//! - `<try>/` holds the files that this try is fetching. A newer try copies
//!   what is in it and never adds to it, since bytes of the older one can
//!   still come late.

use std::collections::BTreeSet;
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::hash::{BuildHasher as _, RandomState};
use std::io::{self, ErrorKind, Read, Write as _};
use std::os::unix::fs::{
    DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _,
};
use std::path::{Path, PathBuf};

use ring::digest;
use tenir_packs::render::model::FETCH_DONE;
use tenir_packs::render::model_fetch::is_checkpoint_folder;

use crate::model::source::{Hash, hex};

/// The folder, beside the files, of those that are not whole. No file of a
/// repository is written into it.
const PARTS: &str = ".tenir-parts";
/// The file in it with the name of the newest try.
const NEWEST: &str = "try";
/// What the names that a fetch gives itself start with.
const OWN: &str = ".tenir-";
/// What the name of a version's folder that is being removed starts with. The
/// version's own is after it.
const GONE: &str = ".tenir-gone-";
/// The mark of a folder that is whole, until it gets its name.
const MARK: &str = "done";

/// The server runs as another user than the fetch, so what is fetched can be
/// read by any.
const FILE_MODE: u32 = 0o644;
const FOLDER_MODE: u32 = 0o755;

/// How much of a file is read at once.
const READ_BYTES: usize = 1 << 20;

/// What went wrong on the volume, and where.
#[derive(Debug)]
pub(super) struct Broke {
    pub path: PathBuf,
    pub error: io::Error,
}

type Result<T> = std::result::Result<T, Broke>;

fn at(path: &Path) -> impl FnOnce(io::Error) -> Broke + '_ {
    move |error| Broke {
        path: path.to_owned(),
        error,
    }
}

/// `result`, where it is no failure that nothing is there.
fn if_there<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(found) => Ok(Some(found)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// What is at `path` itself.
fn look(path: &Path) -> Result<Option<fs::Metadata>> {
    if_there(fs::symlink_metadata(path)).map_err(at(path))
}

/// Makes a folder outlive a crash with what was made, renamed or removed in
/// it.
fn sync(folder: &Path) -> Result<()> {
    match File::open(folder).and_then(|f| f.sync_all()) {
        // Some shared volumes keep their folders safe themselves, and refuse
        // to be asked.
        Err(e) if !matches!(e.kind(), ErrorKind::InvalidInput | ErrorKind::Unsupported) => {
            Err(at(folder)(e))
        }
        _ => Ok(()),
    }
}

/// Lets any user read what is at `path`, whatever the process's own mask took
/// away.
fn open_to_all(path: &Path, mode: u32) -> Result<()> {
    let has = fs::symlink_metadata(path)
        .map_err(at(path))?
        .permissions()
        .mode();
    if has & mode & 0o055 == mode & 0o055 {
        return Ok(());
    }
    fs::set_permissions(path, Permissions::from_mode(has | mode)).map_err(at(path))
}

/// Makes a folder that is not there. A link to one is not one.
fn make(folder: &Path) -> Result<()> {
    if look(folder)?.is_none() {
        match DirBuilder::new().mode(FOLDER_MODE).create(folder) {
            // Another file of the same folder came first.
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            made => made.map_err(at(folder))?,
        }
    }
    if look(folder)?.is_some_and(|found| found.is_dir()) {
        open_to_all(folder, FOLDER_MODE)
    } else {
        Err(at(folder)(ErrorKind::NotADirectory.into()))
    }
}

/// Removes the folders of versions that are gone from `volume`, and gives
/// back their names. A folder that cannot be removed is no reason to stop: it
/// may leave room enough. It comes back with what went wrong.
///
/// A folder first gets a name of Tenir's own, so that none is half gone under
/// the name of a version: an older try that still runs could say that it is
/// whole. And all of them get theirs before the first is removed, which can
/// take minutes: by then a newer fetch can have made a folder that this one
/// is not told to keep.
pub(super) fn clear(
    volume: &Path,
    keep: &BTreeSet<String>,
) -> Result<Vec<(String, Option<Broke>)>> {
    let mut gone = Vec::new();
    let mut to_remove = Vec::new();
    // A name that is given while they are read could come too.
    let entries: io::Result<Vec<_>> = fs::read_dir(volume).and_then(Iterator::collect);
    for entry in entries.map_err(at(volume))? {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let folder = entry.path();
        let is_folder =
            || -> Result<bool> { Ok(look(&folder)?.is_some_and(|found| found.is_dir())) };
        if let Some(name) = name.strip_prefix(GONE) {
            // An earlier try was stopped while it removed it.
            if is_folder()? {
                let version = name.split('-').next().unwrap_or(name);
                to_remove.push((version.to_owned(), folder));
            }
        } else if is_checkpoint_folder(name) && !keep.contains(name) && is_folder()? {
            let to = volume.join(format!("{GONE}{name}-{}", one_of_a_kind()));
            match if_there(fs::rename(&folder, &to)) {
                Ok(Some(())) => to_remove.push((name.to_owned(), to)),
                // Another try of the fetch was faster.
                Ok(None) => {}
                Err(e) => gone.push((name.to_owned(), Some(at(&folder)(e)))),
            }
        }
    }
    if !to_remove.is_empty() {
        sync(volume)?;
    }
    for (name, folder) in to_remove {
        let broke = fs::remove_dir_all(&folder).map_err(at(&folder)).err();
        let broke = broke.filter(|_| !matches!(look(&folder), Ok(None)));
        gone.push((name, broke));
    }
    Ok(gone)
}

/// The bytes that this process can still write to a volume, when the volume
/// says it.
pub(super) fn room(volume: &Path) -> Option<u64> {
    let has = rustix::fs::statvfs(volume).ok()?;
    (has.f_blocks > 0).then(|| has.f_bavail.saturating_mul(has.f_frsize))
}

/// How a try of a fetch stands beside the others of the same files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Standing {
    /// No other try has started since.
    Newest,
    /// One has, and goes on with the files.
    Overtaken,
    /// Every file is there, whichever try fetched the last one.
    Done,
}

/// The folder that a version's files are fetched into, for one try.
#[derive(Clone)]
pub(super) struct Folder {
    volume: PathBuf,
    path: PathBuf,
    /// The name of this try, which no other one has.
    this: String,
    /// The folders of the tries before it.
    earlier: Vec<PathBuf>,
}

impl Folder {
    pub(super) fn new(volume: &Path, name: &str) -> Self {
        Self {
            volume: volume.to_owned(),
            path: volume.join(name),
            this: one_of_a_kind(),
            earlier: Vec::new(),
        }
    }

    fn parts(&self) -> PathBuf {
        self.path.join(PARTS)
    }

    /// Whether every file is there.
    pub(super) fn is_done(&self) -> Result<bool> {
        Ok(look(&self.path)?.is_some_and(|found| found.is_dir())
            && look(&self.path.join(FETCH_DONE))?.is_some_and(|found| found.is_file()))
    }

    /// Makes this try the newest one of the folder.
    pub(super) fn begin(&self) -> Result<()> {
        let parts = self.parts();
        make(&self.path)?;
        make(&parts)?;
        let name = parts.join(format!("{}.new", self.this));
        fs::write(&name, &self.this).map_err(at(&name))?;
        let newest = parts.join(NEWEST);
        fs::rename(&name, &newest).map_err(at(&newest))
    }

    /// Finds what earlier tries left, and makes the folder of this one, after
    /// [`Self::begin`].
    ///
    /// The order is what tells an earlier try from a newer one, whose files
    /// this one must leave alone: a try makes its folder only once it was the
    /// newest. So where a newer one's folder is found, this try is no longer
    /// the newest right after, and ends.
    pub(super) fn go_on(&mut self) -> Result<()> {
        let parts = self.parts();
        for entry in fs::read_dir(&parts).map_err(at(&parts))? {
            let path = entry.map_err(at(&parts))?.path();
            if look(&path)?.is_some_and(|found| found.is_dir()) {
                self.earlier.push(path);
            }
        }
        if self.standing()? != Standing::Newest {
            return Err(at(&parts)(io::Error::other("another try has it")));
        }
        make(&parts.join(&self.this))
    }

    pub(super) fn standing(&self) -> Result<Standing> {
        if self.is_done()? {
            return Ok(Standing::Done);
        }
        let newest = self.parts().join(NEWEST);
        let newest = if_there(fs::read(&newest)).map_err(at(&newest))?;
        Ok(match newest {
            Some(newest) if newest != self.this.as_bytes() => Standing::Overtaken,
            // Another try that was done since takes the name away.
            None if self.is_done()? => Standing::Done,
            _ => Standing::Newest,
        })
    }

    /// Removes what tries left of files that are all there now. It gives back
    /// room and changes nothing else, so that it can fail.
    pub(super) fn tidy(&self) {
        let _ = fs::remove_dir_all(self.parts());
    }

    /// Whether the folder can hold the file `path` of a repository: its name
    /// neither leads out of it nor to what a fetch keeps there for itself.
    pub(super) fn holds(path: &str) -> bool {
        !path.starts_with(OWN)
            && path
                .split('/')
                .all(|part| !matches!(part, "" | "." | "..") && !part.contains('\0'))
    }

    /// Whether the file `path` is there and whole.
    ///
    /// Its content is not read again. A file gets its name only after its
    /// hash was right and its bytes were on the disk, so a crash cannot leave
    /// a wrong one there; and to read hundreds of GB on each try can take as
    /// long as to fetch them.
    pub(super) fn has(&self, path: &str, size: u64) -> Result<bool> {
        // One behind a link is somewhere else.
        for folder in above(path) {
            if !look(&self.path.join(folder))?.is_some_and(|found| found.is_dir()) {
                return Ok(false);
            }
        }
        let found = look(&self.path.join(path))?;
        Ok(found.is_some_and(|found| found.is_file() && found.len() == size))
    }

    /// The most of the file `path`, of `size`, that an earlier try left, and
    /// its bytes.
    fn left(&self, path: &str, size: u64) -> Result<Option<(PathBuf, u64)>> {
        let mut most = None;
        for earlier in &self.earlier {
            let part = earlier.join(part_name(path));
            let found = look(&part)?.filter(|found| found.is_file());
            let len = found.map_or(0, |found| found.len());
            if len <= size && len > most.as_ref().map_or(0, |(_, most)| *most) {
                most = Some((part, len));
            }
        }
        Ok(most)
    }

    /// The bytes of the file `path`, of `size`, that an earlier try left.
    pub(super) fn has_of(&self, path: &str, size: u64) -> Result<u64> {
        Ok(self.left(path, size)?.map_or(0, |(_, len)| len))
    }

    /// Starts the file `path`, of `size`, with a copy of what an earlier try
    /// left of it, when that is no more than `spare` bytes. What the earlier
    /// ones have of it is removed: they are overtaken, and each names its
    /// files only after it saw that they are still its own.
    pub(super) fn open(
        &self,
        path: &str,
        size: u64,
        expected: Hash,
        spare: Option<u64>,
    ) -> Result<Part> {
        self.open_with(path, size, expected, |part| {
            if let Some((left, len)) = self.left(path, size)?
                && spare.is_none_or(|spare| len <= spare)
                // It can still grow, and the try that has it can give it its
                // name.
                && let Some(file) = if_there(File::open(&left)).map_err(at(&left))?
            {
                part.copy(file.take(size), &left)?;
            }
            Ok(())
        })
    }

    /// Something else can fill the volume meanwhile. The file then starts from
    /// nothing, and what the earlier tries had of it gives back its room.
    pub(super) fn open_with(
        &self,
        path: &str,
        size: u64,
        expected: Hash,
        copy: impl FnOnce(&mut Part) -> Result<()>,
    ) -> Result<Part> {
        let mut part = self.start(path, size, expected.clone())?;
        match copy(&mut part) {
            Err(broke) if super::is_full(&broke) => {
                part.discard()?;
                self.forget(path)?;
                self.start(path, size, expected)
            }
            Err(broke) => Err(broke),
            Ok(()) => {
                self.forget(path)?;
                Ok(part)
            }
        }
    }

    /// The file `path` of this try, with nothing in it.
    fn start(&self, path: &str, size: u64, expected: Hash) -> Result<Part> {
        let from = self.parts().join(&self.this).join(part_name(path));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(FILE_MODE)
            .open(&from)
            .map_err(at(&from))?;
        Ok(Part {
            file,
            from,
            hash: expected.start(size),
            expected,
            len: 0,
        })
    }

    /// Removes what earlier tries left of the file `path`.
    pub(super) fn forget(&self, path: &str) -> Result<()> {
        for earlier in &self.earlier {
            let left = earlier.join(part_name(path));
            if_there(fs::remove_file(&left)).map_err(at(&left))?;
        }
        Ok(())
    }

    /// Gives a whole file its name.
    fn keep(&self, part: &Path, path: &str) -> Result<()> {
        let to = self.path.join(path);
        let mut folders: Vec<&Path> = above(path).collect();
        folders.reverse();
        for folder in folders {
            make(&self.path.join(folder))?;
        }
        open_to_all(part, FILE_MODE)?;
        // This takes the place of a link, and never goes through it.
        fs::rename(part, &to).map_err(at(&to))
    }

    /// Says that every file is there: `files` are their paths and sizes, and
    /// each is looked at once more. What was written is on the disk before
    /// that. Another try may say it first.
    ///
    /// The mark is made among this try's own files. So when the folder was
    /// removed since, and is there again for another try, it does not get it.
    pub(super) fn done(&self, files: &[(String, u64)]) -> Result<()> {
        let mut folders = BTreeSet::new();
        for (file, _) in files {
            folders.extend(above(file).map(|folder| self.path.join(folder)));
        }
        // From the innermost out, and the folder itself.
        for folder in folders.iter().rev() {
            sync(folder)?;
        }
        sync(&self.volume)?;
        for (file, size) in files {
            if !self.has(file, *size)? {
                let file = self.path.join(file);
                return Err(at(&file)(io::Error::other("it is not as it was written")));
            }
        }
        let mark = self.parts().join(&self.this).join(MARK);
        File::create(&mark)
            .and_then(|file| file.sync_all())
            .map_err(at(&mark))?;
        open_to_all(&mark, FILE_MODE)?;
        let done = self.path.join(FETCH_DONE);
        fs::rename(&mark, &done).map_err(at(&done))?;
        sync(&self.path)
    }
}

/// A name that no other try gives to anything.
fn one_of_a_kind() -> String {
    // The standard library seeds this from the system's random bytes.
    format!("{:016x}", RandomState::new().hash_one(std::process::id()))
}

/// The name of a file until it is whole. It is made of the file's own, which
/// can be long and have folders in it.
pub(super) fn part_name(path: &str) -> String {
    let name = digest::digest(&digest::SHA256, path.as_bytes());
    hex(&name.as_ref()[..16])
}

/// The folders that the file `path` is in, the innermost first and the root of
/// them all last.
fn above(path: &str) -> impl Iterator<Item = &Path> {
    Path::new(path).ancestors().skip(1)
}

/// A file that is not whole yet.
pub(super) struct Part {
    file: File,
    from: PathBuf,
    hash: digest::Context,
    expected: Hash,
    len: u64,
}

impl Part {
    /// The bytes that are there.
    pub(super) fn len(&self) -> u64 {
        self.len
    }

    fn copy(&mut self, mut from: impl Read, path: &Path) -> Result<()> {
        let mut read = vec![0; READ_BYTES];
        loop {
            match from.read(&mut read) {
                // A shared volume can say only now that it has no room.
                Ok(0) => return self.file.sync_data().map_err(at(&self.from)),
                Ok(n) => self.add(&read[..n])?,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(at(path)(e)),
            }
        }
    }

    pub(super) fn add(&mut self, bytes: &[u8]) -> Result<()> {
        self.file.write_all(bytes).map_err(at(&self.from))?;
        self.hash.update(bytes);
        self.len += bytes.len() as u64;
        Ok(())
    }

    /// Gives the file its name, `path` in `folder`, when its hash is the one
    /// that is listed. When it is not, it is false and nothing is left of it.
    /// What gets the name is the file that was written here and no other: a
    /// newer try can have taken it away.
    pub(super) fn finish(self, folder: &Folder, path: &str) -> Result<bool> {
        if !self.expected.is(self.hash) {
            fs::remove_file(&self.from).map_err(at(&self.from))?;
            return Ok(false);
        }
        self.file.sync_all().map_err(at(&self.from))?;
        let written = self.file.metadata().map_err(at(&self.from))?;
        let named = fs::symlink_metadata(&self.from).map_err(at(&self.from))?;
        if (named.dev(), named.ino(), named.len()) != (written.dev(), written.ino(), self.len) {
            let error = io::Error::other("it is not the file that was written");
            return Err(at(&self.from)(error));
        }
        folder.keep(&self.from, path)?;
        Ok(true)
    }

    /// Removes what is there of it.
    pub(super) fn discard(self) -> Result<()> {
        fs::remove_file(&self.from).map_err(at(&self.from))
    }
}
