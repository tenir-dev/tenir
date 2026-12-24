// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The volume that a model's files are fetched into. Nothing here follows a
//! link, and nothing here is async: each call can wait for a disk.

use std::collections::BTreeSet;
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io::{self, ErrorKind, Read as _, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use ring::digest;
use tenir_packs::render::model::FETCH_DONE;
use tenir_packs::render::model_fetch::is_checkpoint_folder;

/// The folder, beside the files, of those that are not whole. No file of a
/// repository is written into it.
const PARTS: &str = ".tenir-parts";
/// What the names that a fetch gives itself start with.
const OWN: &str = ".tenir-";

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
pub(super) fn clear(
    volume: &Path,
    keep: &BTreeSet<String>,
) -> Result<Vec<(String, Option<Broke>)>> {
    let mut gone = Vec::new();
    for entry in fs::read_dir(volume).map_err(at(volume))? {
        let entry = entry.map_err(at(volume))?;
        let name = entry.file_name();
        let Some(name) = name.to_str().filter(|n| is_checkpoint_folder(n)) else {
            continue;
        };
        let folder = entry.path();
        if keep.contains(name) || !look(&folder)?.is_some_and(|found| found.is_dir()) {
            continue;
        }
        gone.push((name.to_owned(), remove(&folder).err()));
    }
    Ok(gone)
}

/// Removes a folder, and first the file that says it is whole.
fn remove(folder: &Path) -> Result<()> {
    let done = folder.join(FETCH_DONE);
    if_there(fs::remove_file(&done)).map_err(at(&done))?;
    sync(folder)?;
    fs::remove_dir_all(folder).map_err(at(folder))
}

/// The bytes that this process can still write to a volume, when the volume
/// says it.
pub(super) fn room(volume: &Path) -> Option<u64> {
    let has = rustix::fs::statvfs(volume).ok()?;
    (has.f_blocks > 0).then(|| has.f_bavail.saturating_mul(has.f_frsize))
}

/// The hash that a source lists of a file.
#[derive(Clone)]
pub(super) enum Hash {
    Sha256(String),
    /// Git's blob id: the SHA-1 of the content, with its size before it.
    Git(String),
}

impl Hash {
    /// The hash of [`crate::model::File::hash`].
    pub(super) fn of(text: &str) -> Option<Self> {
        let (kind, hash) = text.split_once(':')?;
        let hash = hash.to_ascii_lowercase();
        match kind {
            "sha256" => Some(Self::Sha256(hash)),
            "git" => Some(Self::Git(hash)),
            _ => None,
        }
    }

    fn start(&self, size: u64) -> digest::Context {
        match self {
            Self::Sha256(_) => digest::Context::new(&digest::SHA256),
            Self::Git(_) => {
                let mut hash = digest::Context::new(&digest::SHA1_FOR_LEGACY_USE_ONLY);
                hash.update(format!("blob {size}\0").as_bytes());
                hash
            }
        }
    }

    fn is(&self, hash: digest::Context) -> bool {
        let (Self::Sha256(expected) | Self::Git(expected)) = self;
        hex(hash.finish().as_ref()) == *expected
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The folder that a version's files are fetched into.
#[derive(Clone)]
pub(super) struct Folder {
    volume: PathBuf,
    path: PathBuf,
}

impl Folder {
    pub(super) fn new(volume: &Path, name: &str) -> Self {
        Self {
            volume: volume.to_owned(),
            path: volume.join(name),
        }
    }

    /// Whether every file is there.
    pub(super) fn is_done(&self) -> Result<bool> {
        Ok(look(&self.path)?.is_some_and(|found| found.is_dir())
            && look(&self.path.join(FETCH_DONE))?.is_some_and(|found| found.is_file()))
    }

    /// Makes the folder ready to be written into.
    pub(super) fn make(&self) -> Result<()> {
        make(&self.path)?;
        make(&self.path.join(PARTS))
    }

    /// Whether the folder can hold the file `path` of a repository: its name
    /// neither leads out of it nor to what a fetch keeps there for itself.
    pub(super) fn holds(path: &str) -> bool {
        !path.starts_with(OWN)
            && path
                .split('/')
                .all(|part| !matches!(part, "" | "." | "..") && !part.contains('\0'))
    }

    /// Where a file is until it is whole. Its name is made of the file's own,
    /// which can be long and have folders in it.
    fn part(&self, path: &str) -> PathBuf {
        let name = digest::digest(&digest::SHA256, path.as_bytes());
        self.path.join(PARTS).join(hex(&name.as_ref()[..16]))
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

    /// The bytes of the file `path`, of `size`, that an earlier try left.
    pub(super) fn has_of(&self, path: &str, size: u64) -> Result<u64> {
        let found = look(&self.part(path))?;
        let found = found.filter(|found| found.is_file() && found.len() <= size);
        Ok(found.map_or(0, |found| found.len()))
    }

    /// Goes on with the file `path`, of `size`, from what is there of it.
    pub(super) fn open(&self, path: &str, size: u64, expected: Hash) -> Result<Part> {
        let from = self.part(path);
        if self.has_of(path, size)? == 0 {
            if_there(fs::remove_file(&from)).map_err(at(&from))?;
        }
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(FILE_MODE)
            .open(&from)
            .map_err(at(&from))?;
        // The hash is one of the whole file, so what is there is read.
        let mut hash = expected.start(size);
        let mut len = 0;
        let mut read = vec![0; READ_BYTES];
        loop {
            match file.read(&mut read) {
                Ok(0) => break,
                Ok(n) => {
                    hash.update(&read[..n]);
                    len += n as u64;
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(at(&from)(e)),
            }
        }
        Ok(Part {
            file,
            from,
            hash,
            expected,
            len,
        })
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

    /// Says that every file is there: `files` are their paths. What was
    /// written is on the disk before that.
    pub(super) fn done<'a>(&self, files: impl Iterator<Item = &'a str>) -> Result<()> {
        let parts = self.path.join(PARTS);
        fs::remove_dir_all(&parts).map_err(at(&parts))?;
        let mut folders = BTreeSet::new();
        for file in files {
            folders.extend(above(file).map(|folder| self.path.join(folder)));
        }
        // From the innermost out, and the folder itself.
        for folder in folders.iter().rev() {
            sync(folder)?;
        }
        sync(&self.volume)?;
        let done = self.path.join(FETCH_DONE);
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(FILE_MODE)
            .open(&done)
            .and_then(|file| file.sync_all())
            .map_err(at(&done))?;
        open_to_all(&done, FILE_MODE)?;
        sync(&self.path)
    }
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

    pub(super) fn add(&mut self, bytes: &[u8]) -> Result<()> {
        self.file.write_all(bytes).map_err(at(&self.from))?;
        self.hash.update(bytes);
        self.len += bytes.len() as u64;
        Ok(())
    }

    /// Gives the file its name, `path` in `folder`, when its hash is the one
    /// that is listed. When it is not, it is false and nothing is left of it.
    pub(super) fn finish(self, folder: &Folder, path: &str) -> Result<bool> {
        if !self.expected.is(self.hash) {
            fs::remove_file(&self.from).map_err(at(&self.from))?;
            return Ok(false);
        }
        self.file.sync_all().map_err(at(&self.from))?;
        folder.keep(&self.from, path)?;
        Ok(true)
    }

    /// Removes what is there of it.
    pub(super) fn discard(self) -> Result<()> {
        fs::remove_file(&self.from).map_err(at(&self.from))
    }
}
