// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Logs that are about to be kept: every file under a directory goes through
//! Tenir's secret filter, and any finding is reported, so that a log is
//! committed only when the filter would have nothing to take out of it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

/// One secret the filter found in one file: where, by which rule, and the
/// line as the filter leaves it, with the value replaced by its marker, so
/// that a finding can be read without printing the secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub file: PathBuf,
    pub rule: String,
    /// The line's number, counted from 1.
    pub line: usize,
    /// The line, the value masked, cut to 240 characters.
    pub masked: String,
}

impl std::fmt::Display for Finding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}:{}: {}: {}",
            self.file.display(),
            self.line,
            self.rule,
            self.masked
        )
    }
}

/// Every finding in every file under `dir`, in the order of the files' paths.
pub fn check(dir: &Path) -> anyhow::Result<Vec<Finding>> {
    Ok(scan(dir)?.into_iter().map(|(finding, _)| finding).collect())
}

/// What a finding is, as far as the suite can tell without printing it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A file's name or path, such as `credentialBundlePath:
    /// credential-bundle.pem`: gitleaks' `generic-api-key` matches a field
    /// named like a key or a credential whatever it holds.
    FileName,
    /// Anything else: treated as a secret.
    Value,
}

/// Every finding of every file under `dir`, with what it is.
fn scan(dir: &Path) -> anyhow::Result<Vec<(Finding, Kind)>> {
    let mut files = Vec::new();
    walk(dir, &mut files)?;
    files.sort();
    let all = side_by_side(&files, |file| {
        let bytes = std::fs::read(file)?;
        Ok(findings(file, &String::from_utf8_lossy(&bytes)))
    })?;
    Ok(all.into_iter().flatten().collect())
}

/// What `work` gives for each file, in the files' order. The agents' checks
/// leave tens of megabytes, over which the filter took five minutes one file
/// at a time, so each CPU takes the next file when it is done with one.
fn side_by_side<T: Send>(
    files: &[PathBuf],
    work: impl Fn(&Path) -> anyhow::Result<T> + Sync,
) -> anyhow::Result<Vec<T>> {
    let next = AtomicUsize::new(0);
    let cpus = std::thread::available_parallelism().map_or(1, usize::from);
    let one = || {
        let mut done = Vec::new();
        loop {
            let at = next.fetch_add(1, Ordering::Relaxed);
            let Some(file) = files.get(at) else {
                return anyhow::Ok(done);
            };
            done.push((at, work(file)?));
        }
    };
    let mut all = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..cpus).map(|_| scope.spawn(one)).collect();
        let mut all = Vec::new();
        for worker in workers {
            all.extend(worker.join().expect("a file's filter panicked")?);
        }
        anyhow::Ok(all)
    })?;
    all.sort_by_key(|(at, _)| *at);
    Ok(all.into_iter().map(|(_, given)| given).collect())
}

/// The findings of one text, one for each line that holds a marker in the
/// redacted text: the same secret on several lines is reported on each.
fn findings(file: &Path, text: &str) -> Vec<(Finding, Kind)> {
    let filtered = tenir_secrets::filter(text);
    if filtered.findings.is_empty() {
        return Vec::new();
    }
    let lines: Vec<&str> = text.lines().collect();
    let redacted: Vec<&str> = filtered.text.lines().collect();
    // A secret over several lines (a private key) leaves the lines out of
    // step: then nothing is read as a file's name.
    let aligned = lines.len() == redacted.len();
    let mut out = Vec::new();
    for (n, line) in redacted.iter().enumerate() {
        let parts = if aligned {
            values(lines[n], line)
        } else {
            None
        };
        for found in &filtered.findings {
            if line.contains(&found.marker) {
                let named = found.rule == "generic-api-key"
                    && parts.as_ref().is_some_and(|parts| {
                        parts
                            .iter()
                            .filter(|(marker, _)| *marker == found.marker)
                            .all(|(_, value)| is_a_file_name(value))
                    });
                out.push((
                    Finding {
                        file: file.to_owned(),
                        rule: found.rule.clone(),
                        line: n + 1,
                        masked: shown(line),
                    },
                    if named { Kind::FileName } else { Kind::Value },
                ));
            }
        }
    }
    out
}

/// Each marker of a redacted line with the value it stands for in the
/// original line, in order: the original is the redacted line's text between
/// the markers, with a value in place of each. None when the two do not
/// line up that way, or when two markers touch.
fn values<'a, 'r>(original: &'a str, redacted: &'r str) -> Option<Vec<(&'r str, &'a str)>> {
    // The redacted line as literal text and markers, in turn.
    let mut literals = Vec::new();
    let mut markers = Vec::new();
    let mut rest = redacted;
    while let Some(start) = rest.find("[REDACTED_SECRET:") {
        let end = start + rest[start..].find(']')? + 1;
        literals.push(&rest[..start]);
        markers.push(&rest[start..end]);
        rest = &rest[end..];
    }
    literals.push(rest);
    let mut at = original.strip_prefix(literals[0])?;
    let mut found = Vec::new();
    for (i, marker) in markers.iter().enumerate() {
        let next = literals[i + 1];
        let last = i + 1 == markers.len();
        let value = if last {
            at.strip_suffix(next)?
        } else if next.is_empty() {
            return None;
        } else {
            &at[..at.find(next)?]
        };
        found.push((*marker, value));
        at = &at[value.len() + next.len()..];
    }
    Some(found)
}

/// The line with each value that is not a file's name in place of its
/// marker's value, and each file's name as it was: the redacted line when
/// the two do not line up.
fn masked_line(original: &str, redacted: &str) -> String {
    let Some(parts) = values(original, redacted) else {
        return redacted.to_owned();
    };
    let mut out = String::new();
    let mut rest = redacted;
    for (marker, value) in parts {
        let start = rest.find(marker).unwrap_or(rest.len());
        out.push_str(&rest[..start]);
        out.push_str(if is_a_file_name(value) { value } else { marker });
        rest = rest.get(start + marker.len()..).unwrap_or_default();
    }
    out.push_str(rest);
    out
}

/// A file's name or path: words of lower-case letters, digits, `-` and `_`,
/// joined by `/` and ending in a certificate's, a key file's, a socket's or
/// a configuration file's extension. A random value has upper-case letters
/// or no such ending; the file's content is not in the name.
fn is_a_file_name(value: &str) -> bool {
    let value = value.trim_matches(|c| c == '"' || c == '\'');
    let Some((stem, extension)) = value.rsplit_once('.') else {
        return false;
    };
    ["pem", "crt", "key", "sock", "json", "yaml", "txt"].contains(&extension)
        && !stem.is_empty()
        && stem.split('/').enumerate().all(|(i, part)| {
            (i == 0 && part.is_empty())
                || (!part.is_empty()
                    && part.chars().all(|c| {
                        c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_'
                    }))
        })
}

/// What [`mask`] did to one file.
pub struct Masked {
    pub file: PathBuf,
    /// Each finding, with whether it was masked (a value) or kept (a file's
    /// name).
    pub findings: Vec<(Finding, Kind)>,
    /// Lines that held a JSON Web Token's shape, masked, or that were
    /// masked whole.
    pub tokens: Vec<usize>,
    /// The whole file was replaced by its redacted text: a secret over
    /// several lines.
    pub whole: bool,
}

/// Masks, in every file under `dir`, each value that Tenir's secret filter
/// finds and that is not a file's name, and each JSON Web Token's shape, in
/// place; gives what it did. After it, [`check_traces`] finds nothing that
/// was there.
pub fn mask(dir: &Path) -> anyhow::Result<Vec<Masked>> {
    let mut files = Vec::new();
    walk(dir, &mut files)?;
    files.sort();
    let done = side_by_side(&files, mask_file)?;
    Ok(done.into_iter().flatten().collect())
}

fn mask_file(file: &Path) -> anyhow::Result<Option<Masked>> {
    let bytes = std::fs::read(file)?;
    let original = String::from_utf8_lossy(&bytes).into_owned();
    let found = findings(file, &original);
    // What the filter finds in `text` as it stands.
    let mut now = found.clone();
    let mut text = original.clone();
    let mut whole = false;
    let mut tokens = Vec::new();
    // Masking one value can bare a shorter match the filter had left
    // inside it (run 2, a Deployment's annotation on one line): mask
    // again until nothing but files' names is found.
    for _ in 0..5 {
        if !now.iter().any(|(_, kind)| *kind == Kind::Value) {
            break;
        }
        let filtered = tenir_secrets::filter(&text);
        let lines: Vec<&str> = text.lines().collect();
        let redacted: Vec<&str> = filtered.text.lines().collect();
        let next: Vec<String> = if lines.len() == redacted.len() {
            lines
                .iter()
                .zip(&redacted)
                .map(|(l, r)| {
                    if l == r {
                        (*l).to_owned()
                    } else {
                        masked_line(l, r)
                    }
                })
                .collect()
        } else {
            whole = true;
            redacted.iter().map(|l| (*l).to_owned()).collect()
        };
        text = next.join("\n");
        if original.ends_with('\n') {
            text.push('\n');
        }
        now = findings(file, &text);
    }
    // What five passes did not clear goes whole.
    let left: Vec<usize> = now
        .iter()
        .filter(|(_, kind)| *kind == Kind::Value)
        .map(|(f, _)| f.line)
        .collect();
    let mut out = Vec::new();
    for (n, line) in text.lines().enumerate() {
        if left.contains(&(n + 1)) {
            out.push("[MASKED_LINE: the secret filter still finds a value here]".to_owned());
            tokens.push(n + 1);
        } else if looks_like_a_jwt(line) {
            tokens.push(n + 1);
            out.push(mask_jwts(line));
        } else {
            out.push(line.to_owned());
        }
    }
    if !tokens.is_empty() || !left.is_empty() {
        text = out.join("\n");
        if original.ends_with('\n') {
            text.push('\n');
        }
    }
    if text != original {
        std::fs::write(file, &text)?;
    }
    let masked = !found.is_empty() || !tokens.is_empty();
    Ok(masked.then(|| Masked {
        file: file.to_owned(),
        findings: found,
        tokens,
        whole,
    }))
}

/// What stays in traces that [`mask`] went through: the filter's findings
/// that are not a file's name, JSON Web Tokens' shapes and private keys.
/// Each is a reason to keep nothing.
pub fn check_traces(dir: &Path) -> anyhow::Result<Vec<String>> {
    let mut left: Vec<String> = scan(dir)?
        .into_iter()
        .filter(|(_, kind)| *kind == Kind::Value)
        .map(|(finding, _)| finding.to_string())
        .collect();
    let mut files = Vec::new();
    walk(dir, &mut files)?;
    files.sort();
    for file in files {
        let text = String::from_utf8_lossy(&std::fs::read(&file)?).into_owned();
        for (n, line) in text.lines().enumerate() {
            if line.contains("PRIVATE KEY-----") {
                left.push(format!("{}:{}: a private key", file.display(), n + 1));
            }
            if looks_like_a_jwt(line) {
                left.push(format!("{}:{}: a JSON Web Token", file.display(), n + 1));
            }
        }
    }
    Ok(left)
}

/// Whether the text holds what looks like a signed JSON Web Token: three
/// base64url parts, the first a JSON header.
pub fn looks_like_a_jwt(text: &str) -> bool {
    jwt_spans(text).next().is_some()
}

fn jwt_spans(text: &str) -> impl Iterator<Item = (usize, usize)> + '_ {
    text.match_indices("eyJ").filter_map(|(at, _)| {
        let len: usize = text[at..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            .map(char::len_utf8)
            .sum();
        let token = &text[at..at + len];
        let parts: Vec<&str> = token.split('.').collect();
        (parts.len() >= 3 && parts.iter().take(3).all(|p| p.len() >= 8)).then_some((at, at + len))
    })
}

fn mask_jwts(line: &str) -> String {
    let mut out = String::new();
    let mut from = 0;
    for (start, end) in jwt_spans(line).collect::<Vec<_>>() {
        if start < from {
            continue;
        }
        out.push_str(&line[from..start]);
        out.push_str("[MASKED_JSON_WEB_TOKEN]");
        from = end;
    }
    out.push_str(&line[from..]);
    out
}

/// A redacted line as it may be printed: cut to 240 characters, and not at
/// all when what is left of it still has a token's or a key's shape.
fn shown(line: &str) -> String {
    if line.contains("eyJ") || line.contains("PRIVATE KEY") {
        "(not shown: the rest of the line has a token's or a key's shape)".to_owned()
    } else {
        line.chars().take(240).collect()
    }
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

    /// Suite run 48688791646 kept nothing: gitleaks' generic-api-key matched
    /// the door's and the driver's `credentialBundlePath: credential-bundle.pem`
    /// and `filename: /run/door/client/credential-bundle.pem`.
    #[test]
    fn a_file_name_is_kept_and_a_value_beside_it_is_masked() {
        let dir = tempfile::TempDir::new().unwrap();
        // A fake key, split so that secret scanners skip it.
        let key = concat!("Zq8vN3", "xR7tY2", "mK9pL4", "wB6cH1");
        let file = dir.path().join("door.yaml");
        let text = format!(
            "    credentialBundlePath: credential-bundle.pem\n    filename: /run/door/client/credential-bundle.pem\n    api_key: {key}\nend\n"
        );
        std::fs::write(&file, &text).unwrap();
        assert!(check(dir.path()).unwrap().len() >= 3);

        let masked = mask(dir.path()).unwrap();
        assert_eq!(masked.len(), 1);
        let kinds: Vec<(usize, Kind)> = masked[0]
            .findings
            .iter()
            .map(|(f, k)| (f.line, *k))
            .collect();
        assert_eq!(
            kinds,
            [(1, Kind::FileName), (2, Kind::FileName), (3, Kind::Value)]
        );
        let after = std::fs::read_to_string(&file).unwrap();
        assert!(after.contains("credentialBundlePath: credential-bundle.pem\n"));
        assert!(after.contains("/run/door/client/credential-bundle.pem\n"));
        assert!(!after.contains(key), "{after}");
        assert!(after.ends_with("end\n"));
        assert!(check_traces(dir.path()).unwrap().is_empty());
    }

    #[test]
    fn a_token_is_masked_and_a_digest_is_not() {
        // A made-up token's shape, split so that secret scanners skip it.
        let token = concat!(
            "eyJhbGciOiJSUzI1NiJ9",
            ".",
            "eyJzdWIiOiJ4In0",
            ".",
            "c2lnbmF0dXJlLXg"
        );
        assert!(looks_like_a_jwt(&format!("Bearer {token}\n")));
        assert!(!looks_like_a_jwt("image: localhost:5001/notes@sha256:abc"));
        assert!(!looks_like_a_jwt("eyJ alone"));
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("pod.log");
        std::fs::write(&file, format!("got Bearer {token} ok\n")).unwrap();
        assert!(!check_traces(dir.path()).unwrap().is_empty());
        mask(dir.path()).unwrap();
        let after = std::fs::read_to_string(&file).unwrap();
        assert!(!after.contains(token), "{after}");
        assert!(check_traces(dir.path()).unwrap().is_empty(), "{after}");
    }

    /// Suite run 48725046672: a Deployment's annotation, one line of JSON
    /// with several matches, was still found after it was masked.
    #[test]
    fn a_line_with_several_matches_keeps_its_file_names_and_masks_the_rest() {
        let dir = tempfile::TempDir::new().unwrap();
        // A fake key, split so that secret scanners skip it.
        let key = concat!("Zq8vN3", "xR7tY2", "mK9pL4", "wB6cH1");
        let file = dir.path().join("door.yaml");
        let text = format!(
            "{{\"credentialBundlePath\":\"credential-bundle.pem\",\"api_key\":\"{key}\",\"keyPath\":\"/run/door/client/credential-bundle.pem\"}}\n"
        );
        std::fs::write(&file, &text).unwrap();
        mask(dir.path()).unwrap();
        let after = std::fs::read_to_string(&file).unwrap();
        assert!(!after.contains(key), "{after}");
        assert!(after.contains("credential-bundle.pem\""), "{after}");
        assert!(check_traces(dir.path()).unwrap().is_empty(), "{after}");
        let (redacted, original) = (
            "a [REDACTED_SECRET:x:1] b [REDACTED_SECRET:x:2]",
            "a one b two",
        );
        assert_eq!(
            values(original, redacted),
            Some(vec![
                ("[REDACTED_SECRET:x:1]", "one"),
                ("[REDACTED_SECRET:x:2]", "two")
            ])
        );
    }

    #[test]
    fn a_random_value_with_an_extension_is_no_file_name() {
        assert!(is_a_file_name("credential-bundle.pem"));
        assert!(is_a_file_name("/run/door/client/credential-bundle.pem"));
        assert!(!is_a_file_name("Zq8vN3xR7tY2.pem"));
        assert!(!is_a_file_name("zq8vn3xr7ty2mk9p"));
        assert!(!is_a_file_name("/run/../x.pem"));
    }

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
        assert_eq!(findings[0].line, 1);
        assert!(!findings[0].masked.contains(token), "{findings:?}");
        assert!(
            findings[0]
                .masked
                .starts_with("GITHUB_TOKEN=[REDACTED_SECRET:")
        );
    }
}
