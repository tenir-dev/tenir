// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Where a checkpoint is read from.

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
    /// The source was asked too often. Asking again later works.
    #[error("asked too often: {0}")]
    SlowDown(String),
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
