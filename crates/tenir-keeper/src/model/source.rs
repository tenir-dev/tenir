// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Where a checkpoint is read from.

use std::future::Future;

use ring::digest;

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

/// The hash that a source lists of a file.
#[derive(Clone)]
pub(super) enum Hash {
    Sha256(String),
    /// Git's blob id: the SHA-1 of the content, with its size before it.
    Git(String),
}

impl Hash {
    /// The hash of [`File::hash`].
    pub(super) fn of(text: &str) -> Option<Self> {
        let (kind, hash) = text.split_once(':')?;
        let hash = hash.to_ascii_lowercase();
        match kind {
            "sha256" => Some(Self::Sha256(hash)),
            "git" => Some(Self::Git(hash)),
            _ => None,
        }
    }

    pub(super) fn start(&self, size: u64) -> digest::Context {
        match self {
            Self::Sha256(_) => digest::Context::new(&digest::SHA256),
            Self::Git(_) => {
                let mut hash = digest::Context::new(&digest::SHA1_FOR_LEGACY_USE_ONLY);
                hash.update(format!("blob {size}\0").as_bytes());
                hash
            }
        }
    }

    pub(super) fn is(&self, hash: digest::Context) -> bool {
        let (Self::Sha256(expected) | Self::Git(expected)) = self;
        hex(hash.finish().as_ref()) == *expected
    }
}

pub(super) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Whether `content` is all of `file`, as its source lists it.
pub(super) fn is_whole(file: &File, content: &[u8]) -> bool {
    let Some(expected) = Hash::of(&file.hash) else {
        return false;
    };
    let mut hash = expected.start(file.size);
    hash.update(content);
    content.len() as u64 == file.size && expected.is(hash)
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

    /// A whole file of those listed at `commit`, of at most `at_most` bytes.
    /// What comes is its content as it is listed, or it is no answer.
    fn read(
        &self,
        commit: &str,
        file: &File,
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
