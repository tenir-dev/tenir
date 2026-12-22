// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Where a checkpoint is read from.

use std::collections::BTreeMap;
use std::future::Future;

/// One file of a checkpoint, as its source lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    /// Its path from the checkpoint's root.
    pub path: String,
    /// Its size in bytes.
    pub size: u64,
    /// Its hash, with the kind before it: `sha256:` of the content for a
    /// large file, `git:` and Git's blob id for a small one.
    pub hash: String,
}

/// The most files that Tenir lists of a repository. The most seen in a real
/// one was 436.
pub const FILES_MAX: usize = 20_000;

/// Why a source did not give what it was asked for.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SourceError {
    /// There is no such repository, or it is private: a source answers the
    /// same for both.
    #[error("there is no such repository, or it is private")]
    NoRepository,
    #[error("the repository has no such revision")]
    NoRevision,
    /// The repository is there, and its files are for some accounts only.
    #[error("the repository's files are only for accounts that were given access")]
    Gated,
    /// The source does not accept the credential itself.
    #[error("the source does not accept the credential")]
    CredentialRefused,
    #[error("the repository has no such file")]
    NoFile,
    #[error("the file is larger than what was asked for")]
    TooLarge,
    /// The repository has more files than Tenir lists.
    #[error("the repository has too many files")]
    TooManyFiles,
    /// No answer, or none that can be used. Asking again later can work.
    /// The text is for a log: it holds no address and no credential.
    #[error("no usable answer: {0}")]
    NoAnswer(String),
}

/// One checkpoint's repository, at any revision.
///
/// A [`super::Refusal`] speaks of a model on the Hugging Face hub: its page,
/// its revisions, its token. A source of another kind needs sentences of its
/// own there.
pub trait Source: Send + Sync {
    /// The repository's name, as the team wrote it.
    fn name(&self) -> &str;

    /// Whether it is read with a credential.
    fn has_credential(&self) -> bool;

    /// The commit that `revision`, a branch, a tag or a commit, stands for.
    fn commit(&self, revision: &str) -> impl Future<Output = Result<String, SourceError>> + Send;

    /// Every file at `commit`.
    fn files(&self, commit: &str) -> impl Future<Output = Result<Vec<File>, SourceError>> + Send;

    /// A whole file, of at most `at_most` bytes.
    fn read(
        &self,
        commit: &str,
        path: &str,
        at_most: u64,
    ) -> impl Future<Output = Result<Vec<u8>, SourceError>> + Send;

    /// Exactly `len` bytes of a file, from byte `start`.
    fn range(
        &self,
        commit: &str,
        path: &str,
        start: u64,
        len: u64,
    ) -> impl Future<Output = Result<Vec<u8>, SourceError>> + Send;
}

/// A checkpoint held in memory, for tests. A file can hold only its first
/// bytes: a read past them gets no answer.
#[derive(Debug, Clone, Default)]
pub struct InMemory {
    name: String,
    commit: String,
    revisions: Vec<String>,
    files: BTreeMap<String, (File, Vec<u8>)>,
    credential: bool,
    fails: Option<SourceError>,
    reads_fail: Option<SourceError>,
}

impl InMemory {
    /// A repository with no file, whose branch `main` is at `commit`.
    pub fn new(name: &str, commit: &str) -> Self {
        Self {
            name: name.into(),
            commit: commit.into(),
            revisions: vec!["main".into(), commit.into()],
            ..Self::default()
        }
    }

    /// With this file, of which only `content` can be read.
    pub fn with(mut self, file: File, content: &[u8]) -> Self {
        self.files
            .insert(file.path.clone(), (file, content.to_vec()));
        self
    }

    /// Read with a credential.
    pub fn with_credential(mut self) -> Self {
        self.credential = true;
        self
    }

    /// Everything asked of it ends so.
    pub fn failing(mut self, how: SourceError) -> Self {
        self.fails = Some(how);
        self
    }

    /// It lists its files, and reading one ends so.
    pub fn failing_reads(mut self, how: SourceError) -> Self {
        self.reads_fail = Some(how);
        self
    }

    fn at(&self, commit: &str) -> Result<(), SourceError> {
        match &self.fails {
            Some(how) => Err(how.clone()),
            None if commit == self.commit => Ok(()),
            None => Err(SourceError::NoRevision),
        }
    }

    fn file(&self, commit: &str, path: &str) -> Result<&(File, Vec<u8>), SourceError> {
        self.at(commit)?;
        if let Some(how) = &self.reads_fail {
            return Err(how.clone());
        }
        self.files.get(path).ok_or(SourceError::NoFile)
    }

    fn part(&self, commit: &str, path: &str, start: u64, len: u64) -> Result<Vec<u8>, SourceError> {
        let (_, content) = self.file(commit, path)?;
        usize::try_from(start)
            .ok()
            .zip(usize::try_from(len).ok())
            .and_then(|(start, len)| content.get(start..start.checked_add(len)?))
            .map(<[u8]>::to_vec)
            .ok_or_else(|| SourceError::NoAnswer("these bytes are not held in memory".into()))
    }
}

impl Source for InMemory {
    fn name(&self) -> &str {
        &self.name
    }

    fn has_credential(&self) -> bool {
        self.credential
    }

    async fn commit(&self, revision: &str) -> Result<String, SourceError> {
        self.at(&self.commit)?;
        if self.revisions.iter().any(|r| r == revision) {
            Ok(self.commit.clone())
        } else {
            Err(SourceError::NoRevision)
        }
    }

    async fn files(&self, commit: &str) -> Result<Vec<File>, SourceError> {
        self.at(commit)?;
        Ok(self.files.values().map(|(file, _)| file.clone()).collect())
    }

    async fn read(&self, commit: &str, path: &str, at_most: u64) -> Result<Vec<u8>, SourceError> {
        let size = self.file(commit, path)?.0.size;
        if size > at_most {
            return Err(SourceError::TooLarge);
        }
        self.part(commit, path, 0, size)
    }

    async fn range(
        &self,
        commit: &str,
        path: &str,
        start: u64,
        len: u64,
    ) -> Result<Vec<u8>, SourceError> {
        self.part(commit, path, start, len)
    }
}
