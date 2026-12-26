// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The names that flags had before each kind of value had one name on every
//! command. A command line that uses one goes on working, and says once, on
//! the standard error, what to type from now on. `verify`, `starts` and
//! `follows` take `--repo` for good and say nothing of it: the gate's
//! workflow is a copy in each record, which no release changes, and it posts
//! what `verify` prints.

/// A command, the name a flag had on it, and the name it has now.
pub const OLD: &[(&str, &str, &str)] = &[
    ("accept", "--repo", "--record"),
    ("accept", "--local", "--dir"),
    ("decide", "--repo", "--record"),
    ("decide", "--local", "--dir"),
    ("declare", "--repo", "--record"),
    ("declare", "--local", "--dir"),
    ("retire", "--repo", "--record"),
    ("retire", "--local", "--dir"),
    ("hold", "--repo", "--record"),
    ("hold", "--local", "--dir"),
    ("release", "--repo", "--record"),
    ("release", "--local", "--dir"),
    ("pin", "--repo", "--record"),
    ("pin", "--local", "--dir"),
    ("init", "--repo", "--dir"),
    ("render", "--repo", "--dir"),
    ("install", "--repository", "--record"),
    ("slack", "--repository", "--record"),
    ("console", "--repository", "--record"),
    ("onboard", "--repository", "--record"),
    ("onboard", "--until", "--stop-after"),
];

/// What to say of the old names on a command line that parsed, a line for
/// each one used.
pub fn notices(args: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut args = args.into_iter().skip(1);
    let Some(command) = args.next() else {
        return Vec::new();
    };
    let mut lines: Vec<String> = Vec::new();
    let mut args = args.take_while(|arg| arg != "--").peekable();
    while let Some(arg) = args.next() {
        let (flag, value) = match arg.split_once('=') {
            Some((flag, value)) => (flag.to_owned(), Some(value.to_owned())),
            None => (arg, None),
        };
        let Some((_, old, new)) = OLD.iter().find(|(c, old, _)| *c == command && *old == flag)
        else {
            continue;
        };
        let value = value.or_else(|| args.peek().cloned()).unwrap_or_default();
        let value = super::snapshot_storage::shell_word(&value);
        lines.push(format!(
            "tenir: {old} is {new} now: type {new} {value} from now on. {old} still works."
        ));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(line: &str) -> Vec<String> {
        notices(line.split_whitespace().map(str::to_owned))
    }

    #[test]
    fn an_old_name_is_told_with_what_to_type() {
        assert_eq!(
            said("tenir hold --cluster lab --repo acme/record"),
            [
                "tenir: --repo is --record now: type --record acme/record from now on. --repo still works."
            ]
        );
        assert_eq!(said("tenir onboard next --until=record").len(), 1);
        for quiet in [
            "tenir",
            "tenir hold --cluster lab --record acme/record",
            // A day, as before.
            "tenir pin ax 1.4 --cluster lab --until 2027-01-31",
            // The gate's workflow, whose copies stay as they are.
            "tenir verify --repo /record --base a --head b --actor alice",
            "tenir starts --repo /record main",
            "tenir follows --repo /record --at-least 0.9.0 main",
            "tenir declare -- --repo",
        ] {
            assert!(said(quiet).is_empty(), "{quiet}");
        }
    }
}
