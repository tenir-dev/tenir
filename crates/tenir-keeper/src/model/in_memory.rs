// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A checkpoint held in memory, for tests.

use std::collections::BTreeMap;

use super::source::{File, Source, SourceError};

/// A file can hold only its first bytes: a read past them gets no answer.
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

    /// With this tag on its commit.
    pub fn tagged(mut self, tag: &str) -> Self {
        self.revisions.push(tag.into());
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

    async fn read(&self, commit: &str, file: &File, at_most: u64) -> Result<Vec<u8>, SourceError> {
        let path = &file.path;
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
