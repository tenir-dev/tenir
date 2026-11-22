// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Output};

use tenir_record::Snapshot;

fn init(repo: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tenir"))
        .arg("init")
        .arg("--repo")
        .arg(repo)
        .args(args)
        .output()
        .unwrap()
}

fn tree(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let relative = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                out.insert(relative, std::fs::read_to_string(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn render(tree: &BTreeMap<String, String>) -> String {
    tree.iter()
        .map(|(path, content)| format!("==> {path}\n{content}"))
        .collect()
}

#[test]
fn init_writes_a_record_that_loads() {
    let repo = tempfile::tempdir().unwrap();
    let out = init(
        repo.path(),
        &["--cluster", "lab", "--ops", "avery", "--ops", "alice"],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "wrote   charter/lab.yaml\n\
         wrote   .github/workflows/tenir-verify.yml\n\
         wrote   CODEOWNERS\n\
         wrote   README.md\n"
    );
    let files = tree(repo.path());
    insta::assert_snapshot!("init_tree", render(&files));

    let (snapshot, errors) = Snapshot::from_dir(repo.path()).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    let charter = &snapshot.charters.values().next().unwrap();
    assert!(charter.is_ops("alice") && charter.is_ops("avery"));
    assert!(charter.is_bot("tenir[bot]"));
}

/// A report of `tenir preflight --json` on the observations recorded from AX's kind cluster.
fn preflight_report(dir: &Path, edit: impl Fn(&mut serde_json::Value)) -> std::path::PathBuf {
    let observations =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/preflight/ax-e2e.json");
    let out = Command::new(env!("CARGO_BIN_EXE_tenir"))
        .args(["preflight", "--json", "--observations"])
        .arg(observations)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    edit(&mut report);
    let file = dir.join("preflight.json");
    std::fs::write(&file, serde_json::to_vec(&report).unwrap()).unwrap();
    file
}

#[test]
fn from_preflight_fills_what_must_be_reused() {
    let repo = tempfile::tempdir().unwrap();
    let report = preflight_report(repo.path(), |_| {});
    let out = init(
        repo.path(),
        &[
            "--cluster",
            "lab",
            "--ops",
            "avery",
            "--from-preflight",
            report.to_str().unwrap(),
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let charter = std::fs::read_to_string(repo.path().join("charter/lab.yaml")).unwrap();
    insta::assert_snapshot!("charter_from_preflight", charter);

    std::fs::remove_file(&report).unwrap();
    let (snapshot, errors) = Snapshot::from_dir(repo.path()).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    let charter = snapshot.charters.values().next().unwrap();
    assert!(
        charter.must_reuse.gitops.is_none(),
        "no engine was there, so Tenir installs Argo CD"
    );
    assert_eq!(
        charter
            .must_reuse
            .registry
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("localhost:5001/tenir")
    );
}

#[test]
fn from_preflight_with_argo_cd_reuses_it_and_with_flux_says_why_not() {
    for (engine, reused) in [("argo-cd", true), ("flux", false)] {
        let repo = tempfile::tempdir().unwrap();
        let report = preflight_report(repo.path(), |r| r["gitops"]["engine"] = engine.into());
        let out = init(
            repo.path(),
            &[
                "--cluster",
                "lab",
                "--ops",
                "avery",
                "--from-preflight",
                report.to_str().unwrap(),
            ],
        );
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let text = std::fs::read_to_string(repo.path().join("charter/lab.yaml")).unwrap();
        assert_eq!(
            text.contains("\nmustReuse: { gitops: argo-cd, "),
            reused,
            "{engine}: {text}"
        );
        assert_eq!(
            text.contains("# Flux is there, and Tenir drives Argo CD only for now"),
            !reused,
            "{engine}"
        );

        std::fs::remove_file(&report).unwrap();
        let (_, errors) = Snapshot::from_dir(repo.path()).unwrap();
        assert!(errors.is_empty(), "{engine}: {errors:#?}");
    }
}

#[test]
fn a_second_run_changes_nothing() {
    let repo = tempfile::tempdir().unwrap();
    assert!(
        init(repo.path(), &["--cluster", "lab", "--ops", "avery"])
            .status
            .success()
    );
    std::fs::write(repo.path().join("README.md"), "Our own README.\n").unwrap();
    let before = tree(repo.path());

    let out = init(repo.path(), &["--cluster", "lab", "--ops", "someone-else"]);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "kept    charter/lab.yaml\n\
         kept    .github/workflows/tenir-verify.yml\n\
         kept    CODEOWNERS\n\
         kept    README.md\n"
    );
    assert_eq!(tree(repo.path()), before, "init never overwrites a file");
}

#[test]
fn init_refuses_bad_names_and_bot_ops() {
    let repo = tempfile::tempdir().unwrap();
    for (args, message) in [
        (vec!["--cluster", "Lab", "--ops", "avery"], "--cluster"),
        (vec!["--cluster", "lab", "--ops", "not a login"], "--ops"),
        (
            vec!["--cluster", "lab", "--ops", "tenir[bot]"],
            "a bot cannot be ops",
        ),
    ] {
        let out = init(repo.path(), &args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(stderr.contains(message), "{args:?}: {stderr}");
    }
    assert!(
        tree(repo.path()).is_empty(),
        "nothing is written when an argument is wrong"
    );
}
