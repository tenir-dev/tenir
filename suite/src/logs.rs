// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Logs that are about to be kept: every file under a directory goes through
//! Tenir's secret filter, and any finding is reported, so that a log is
//! committed only when the filter would have nothing to take out of it.

use std::path::{Path, PathBuf};

/// One secret the filter found in one file.
#[derive(Debug, PartialEq, Eq)]
pub struct Finding {
    pub file: PathBuf,
    pub rule: String,
}

/// Every finding in every file under `dir`, in the order of the files' paths.
pub fn check(dir: &Path) -> anyhow::Result<Vec<Finding>> {
    let mut files = Vec::new();
    walk(dir, &mut files)?;
    files.sort();
    let mut findings = Vec::new();
    for file in files {
        let bytes = std::fs::read(&file)?;
        let text = String::from_utf8_lossy(&bytes);
        for found in tenir_secrets::filter(&text).findings {
            findings.push(Finding {
                file: file.clone(),
                rule: found.rule,
            });
        }
    }
    Ok(findings)
}

fn walk(dir: &Path, files: &mut Vec<PathBuf>) -> anyhow::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            walk(&path, files)?;
        } else {
            files.push(path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clean_log_has_no_finding() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("first-task.log"), "PASS first-task\n").unwrap();
        assert!(check(dir.path()).unwrap().is_empty());
    }

    #[test]
    fn a_token_in_a_log_is_found_with_its_file() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir(dir.path().join("live")).unwrap();
        std::fs::write(dir.path().join("live/clean.log"), "ok\n").unwrap();
        // A fake token in GitHub's format, split so that secret scanners skip it.
        let token = concat!("ghp_", "Kx9mP2nQ8rT4vW7yZ3cF6hJ1lN5sA9bD2eG5");
        let leaked = dir.path().join("live/leaked.log");
        std::fs::write(&leaked, format!("GITHUB_TOKEN={token}\n")).unwrap();
        let findings = check(dir.path()).unwrap();
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].file, leaked);
    }
}
