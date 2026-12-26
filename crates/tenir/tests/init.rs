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

/// The gate's workflow pulls Tenir's image, the release it starts with and the
/// release it judges with, from the repository that the record's variable
/// `TENIR_IMAGE_REPOSITORY` names, and from tenir-dev's without it. A record
/// outside the organisation can then judge with a copy it can pull.
/// The gate's script runs under `set -u`, and a bash before 4.4, such as
/// macOS's own 3.2 on a self-hosted runner, refuses to expand an empty array
/// there: the run fails before the gate's app posts any check. So every
/// array that the script may leave empty is expanded with a guard,
/// `${name[@]+"${name[@]}"}`, which gives nothing when it is empty.
#[test]
fn the_gate_s_script_expands_no_array_that_may_be_empty_without_a_guard() {
    let repo = tempfile::tempdir().unwrap();
    let out = init(repo.path(), &["--cluster", "lab", "--ops", "avery"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let workflow =
        std::fs::read_to_string(repo.path().join(".github/workflows/tenir-verify.yml")).unwrap();
    let mut emptied: Vec<&str> = workflow
        .lines()
        .filter_map(|line| line.trim().strip_suffix("=()"))
        .filter(|name| name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        .collect();
    emptied.sort_unstable();
    emptied.dedup();
    assert!(emptied.contains(&"approvals"), "{emptied:?}");
    for name in emptied {
        let plain = format!("\"${{{name}[@]}}\"");
        let guarded = format!("${{{name}[@]+\"${{{name}[@]}}\"}}");
        let expanded = workflow.matches(plain.as_str()).count();
        assert!(expanded > 0, "{name} is expanded somewhere");
        assert_eq!(
            expanded,
            workflow.matches(guarded.as_str()).count(),
            "every expansion of {name}, which may be empty, is {guarded}"
        );
    }
}

#[test]
fn the_gate_pulls_its_image_from_the_repository_the_record_names() {
    let repo = tempfile::tempdir().unwrap();
    let out = init(repo.path(), &["--cluster", "lab", "--ops", "avery"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let workflow =
        std::fs::read_to_string(repo.path().join(".github/workflows/tenir-verify.yml")).unwrap();
    let repository =
        "TENIR_IMAGE_REPOSITORY: ${{ vars.TENIR_IMAGE_REPOSITORY || 'ghcr.io/tenir-dev/tenir' }}";
    assert!(workflow.contains(repository), "{workflow}");
    let named: Vec<&str> = workflow
        .lines()
        .filter(|line| line.contains("ghcr.io/"))
        .collect();
    assert_eq!(
        named,
        [format!("      {repository}")],
        "only the default names a registry"
    );
    let release = format!("TENIR_RELEASE: \"{}\"", env!("CARGO_PKG_VERSION"));
    assert!(workflow.contains(&release), "{workflow}");
    for pull in [
        r#"docker pull -q "${TENIR_IMAGE_REPOSITORY}:${TENIR_RELEASE}""#,
        r#"image="${TENIR_IMAGE_REPOSITORY}:${judge}""#,
    ] {
        assert!(workflow.contains(pull), "{pull} in {workflow}");
    }
}

/// Stand-ins for the programs the gate's workflow calls. `docker` writes
/// down each call, and refuses a mount other than the record.
const GATE_STAND_INS: [(&str, &str); 3] = [
    (
        "docker",
        r#"#!/bin/bash
set -euo pipefail
echo "$*" >> "${STAND_IN}/docker"
case "$1" in
  login)
    cat > /dev/null
    mkdir -p "${HOME}/.docker"
    (umask 077; echo '{"auths":{"ghcr.io":{"auth":"b25l"}}}' > "${HOME}/.docker/config.json")
    exit 0 ;;
  pull)
    cp "${HOME}/.docker/config.json" "${STAND_IN}/sign-in"
    exit 0 ;;
esac
shift
while [ $# -gt 0 ]; do
  case "$1" in
    --rm) shift ;;
    -e) shift 2 ;;
    -v)
      case "$2" in
        */record:/record) ;;
        *) echo "unknown mount $2" >&2; exit 125 ;;
      esac
      shift 2 ;;
    *) break ;;
  esac
done
case "$2" in
  follows) echo 9.9.9 ;;
  verify) echo "judged" ;;
esac
"#,
    ),
    (
        "git",
        r#"#!/bin/bash
case "$*" in
  *rev-parse*) echo 2222222222222222222222222222222222222222 ;;
  "init -q record") mkdir record ;;
esac
"#,
    ),
    (
        "gh",
        r#"#!/bin/bash
case "$*" in
  *check-runs*) cp check.json "${STAND_IN}/check.json" ;;
  *activity*) printf 'push\talice\t1111\t2222222222222222222222222222222222222222\t2026-12-01T06:00:00Z\nbranch_creation\talice\t0000\t1111\t2026-12-01T05:00:00Z\n' ;;
  *reviews*) ;;
  *pulls/1) echo '{"state":"open","created_at":"2026-12-01T05:30:00Z","user":{"login":"alice"},
    "base":{"sha":"1111","ref":"main","repo":{"id":1,"default_branch":"main"}},
    "head":{"sha":"2222222222222222222222222222222222222222","ref":"change","repo":{"id":1}}}' ;;
  *) echo "unknown: gh $*" >&2; exit 1 ;;
esac
"#,
    ),
];

/// The script of the workflow's step called `name`.
fn step_script(workflow: &str, name: &str) -> String {
    let mut lines = workflow
        .lines()
        .skip_while(|line| *line != format!("      - name: {name}"))
        .skip_while(|line| *line != "        run: |");
    assert!(lines.next().is_some(), "{name} has a script");
    lines
        .take_while(|line| line.is_empty() || line.starts_with("          "))
        .map(|line| format!("{}\n", line.trim_start_matches("          ")))
        .collect()
}

/// The registry sign-in pulls Tenir's own image, and never enters a
/// container: the gate leaves the images it would read with it to the keeper.
#[cfg(unix)]
#[test]
fn the_gate_s_sign_in_pulls_tenir_s_image_and_enters_no_container() {
    use std::os::unix::fs::PermissionsExt as _;

    let repo = tempfile::tempdir().unwrap();
    let out = init(repo.path(), &["--cluster", "lab", "--ops", "avery"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let workflow =
        std::fs::read_to_string(repo.path().join(".github/workflows/tenir-verify.yml")).unwrap();

    let runner = tempfile::tempdir().unwrap();
    let at = |name: &str| runner.path().join(name);
    for dir in ["bin", "home", "work", "stand-in"] {
        std::fs::create_dir(at(dir)).unwrap();
    }
    for (name, script) in GATE_STAND_INS {
        let file = at("bin").join(name);
        std::fs::write(&file, script).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    for step in [
        "The Tenir image",
        "Check each pull request and post tenir/verify",
    ] {
        let path = format!(
            "{}:{}",
            at("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let out = Command::new("bash")
            .args(["-c", &step_script(&workflow, step)])
            .current_dir(at("work"))
            .env("PATH", path)
            .env("HOME", at("home"))
            .env("RUNNER_TEMP", runner.path())
            .env("STAND_IN", at("stand-in"))
            .env("GH_TOKEN", "stand-in")
            .env("GITHUB_ACTOR", "alice")
            .env("GITHUB_REPOSITORY", "acme/record")
            .env("TENIR_IMAGE_REPOSITORY", "ghcr.io/acme/tenir")
            .env("TENIR_RELEASE", "9.9.9")
            .env("ONLY", "1")
            .env("CHECKS_TOKEN", "stand-in")
            .env(
                "REGISTRY_AUTH",
                r#"{"auths":{"registry.example.net":{"auth":"dHdv"}}}"#,
            )
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{step}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let read = |name: &str| std::fs::read_to_string(at("stand-in").join(name)).unwrap();
    let check: serde_json::Value = serde_json::from_str(&read("check.json")).unwrap();
    assert_eq!(check["conclusion"], "success", "{check:#}");
    let sign_in: serde_json::Value = serde_json::from_str(&read("sign-in")).unwrap();
    assert_eq!(sign_in["auths"]["registry.example.net"]["auth"], "dHdv");
    assert_eq!(sign_in["auths"]["ghcr.io"]["auth"], "b25l");
    let mode = std::fs::metadata(at("home").join(".docker/config.json"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600, "the runner's user alone");

    let docker = read("docker");
    let verify: Vec<&str> = docker
        .lines()
        .filter(|call| call.contains(" verify "))
        .collect();
    assert_eq!(verify.len(), 1, "{docker}");
    assert!(verify[0].contains(" --images-by-keeper "), "{docker}");
    for call in docker.lines().filter(|call| call.starts_with("run ")) {
        assert!(
            !call.contains(".docker") && !call.contains("DOCKER_CONFIG"),
            "{call}"
        );
    }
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
    assert!(
        charter.must_reuse.registry.is_none(),
        "the registry block alone"
    );
    let registry = charter
        .registry
        .as_ref()
        .expect("the registry preflight saw");
    assert_eq!(registry.wraps.as_str(), "localhost:5001/tenir");
    assert_eq!(registry.push_secret.as_str(), "tenir-registry-push");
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
            text.contains("\nmustReuse: { gitops: argo-cd }"),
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
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(stderr.contains(message), "{args:?}: {stderr}");
    }
    assert!(
        tree(repo.path()).is_empty(),
        "nothing is written when an argument is wrong"
    );
}

#[test]
fn init_passes_the_snapshot_settings_on_when_asked() {
    let repo = tempfile::tempdir().unwrap();
    let out = init(
        repo.path(),
        &[
            "--cluster",
            "lab",
            "--ops",
            "avery",
            "--snapshot-setting",
            "storage.snapshotLocation=s3://acme-ate-snapshots/",
            "--snapshot-setting",
            "storage.bucketName=acme-ate-snapshots",
            "--snapshot-plugin-env",
            "ATE_STORAGE_BACKEND=s3",
            "--snapshot-plugin-env",
            "AWS_S3_USE_PATH_STYLE=true",
            "--snapshot-secret",
            "acme-snapshot-keys",
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let charter = std::fs::read_to_string(repo.path().join("charter/lab.yaml")).unwrap();
    assert!(
        charter.contains("\nsnapshotStorage:\n  settings:\n    storage.bucketName: \"acme-ate-snapshots\"\n    storage.snapshotLocation: \"s3://acme-ate-snapshots/\"\n  plugin:\n    \"ATE_STORAGE_BACKEND\": \"s3\"\n    \"AWS_S3_USE_PATH_STYLE\": \"true\"\n  secret: acme-snapshot-keys\n"),
        "{charter}"
    );
    let (snapshot, errors) = Snapshot::from_dir(repo.path()).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    let storage = snapshot
        .charters
        .values()
        .next()
        .unwrap()
        .snapshot_storage
        .clone()
        .unwrap();
    assert_eq!(
        storage.location().as_deref(),
        Some("s3://acme-ate-snapshots/")
    );
    assert_eq!(storage.secret(), Some("acme-snapshot-keys"));

    for (args, why) in [
        (
            &["--snapshot-plugin-env", "ATE_STORAGE_BACKEND=s3"][..],
            "give --snapshot-setting storage.snapshotLocation",
        ),
        (
            &["--snapshot-setting", "storage.bucketName=acme"][..],
            "storage.snapshotLocation is missing",
        ),
        (
            &[
                "--snapshot-setting",
                "storage.snapshotLocation=s3://acme/",
                "--snapshot-setting",
                "ateapi.logLevel=debug",
            ][..],
            "--snapshot-setting ateapi.logLevel: is not one of Agent Substrate's storage settings",
        ),
        (
            &[
                "--snapshot-setting",
                "storage.snapshotLocation=s3://acme/",
                "--snapshot-plugin-env",
                "AWS_ENDPOINT_URL=https://x.example.com/{bucket}",
            ][..],
            "a character YAML reads as its own",
        ),
    ] {
        let repo = tempfile::tempdir().unwrap();
        let mut all = vec!["--cluster", "lab", "--ops", "avery"];
        all.extend_from_slice(args);
        let out = init(repo.path(), &all);
        assert!(!out.status.success(), "{args:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(why), "{args:?}: {stderr}");
        assert!(
            !repo.path().join("charter").exists(),
            "{args:?} wrote a charter"
        );
    }
}

#[test]
fn init_names_the_nodes_image_credential_provider_when_asked() {
    const CONFIG: &str = "--image-credential-provider-config";
    const BIN_DIR: &str = "--image-credential-provider-bin-dir";
    let charter = |args: &[&str]| {
        let repo = tempfile::tempdir().unwrap();
        let mut all = vec!["--cluster", "lab", "--ops", "avery"];
        all.extend_from_slice(args);
        let out = init(repo.path(), &all);
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        if !out.status.success() {
            assert!(!repo.path().join("charter").exists(), "{args:?}");
            return Err(stderr);
        }
        let (snapshot, errors) = Snapshot::from_dir(repo.path()).unwrap();
        assert!(errors.is_empty(), "{errors:#?}");
        Ok(snapshot.charters.into_values().next().unwrap())
    };
    let named = charter(&[CONFIG, "/etc/kubelet/providers.yaml", BIN_DIR, "/opt/bin/"])
        .unwrap()
        .image_credential_provider
        .unwrap();
    assert_eq!(named.config.as_str(), "/etc/kubelet/providers.yaml");
    assert_eq!(named.bin_dir.as_str(), "/opt/bin");
    assert!(charter(&[]).unwrap().image_credential_provider.is_none());

    for (args, why) in [
        (&[CONFIG, "/etc/providers.yaml"][..], BIN_DIR),
        (&[BIN_DIR, "/opt/bin"][..], CONFIG),
        (
            &[CONFIG, "providers.yaml", BIN_DIR, "/opt/bin"][..],
            "is not a path on the nodes",
        ),
    ] {
        let stderr = charter(args).unwrap_err();
        assert!(stderr.contains(why), "{args:?}: {stderr}");
    }
}

#[test]
fn init_names_the_database_volume_when_asked() {
    const SIZE: &str = "--database-volume-size";
    const CLASS: &str = "--database-storage-class";
    let charter = |args: &[&str]| {
        let repo = tempfile::tempdir().unwrap();
        let mut all = vec!["--cluster", "lab", "--ops", "avery"];
        all.extend_from_slice(args);
        let out = init(repo.path(), &all);
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        if !out.status.success() {
            assert!(!repo.path().join("charter").exists(), "{args:?}");
            return Err(stderr);
        }
        let (snapshot, errors) = Snapshot::from_dir(repo.path()).unwrap();
        assert!(errors.is_empty(), "{errors:#?}");
        Ok(snapshot.charters.into_values().next().unwrap())
    };
    let named = charter(&[SIZE, "100Gi", CLASS, "standard-rwo"])
        .unwrap()
        .database_volume
        .unwrap();
    assert_eq!(named.size.unwrap().as_str(), "100Gi");
    assert_eq!(named.storage_class.unwrap().as_str(), "standard-rwo");
    let size_alone = charter(&[SIZE, "50Gi"]).unwrap().database_volume.unwrap();
    assert_eq!(size_alone.size.unwrap().as_str(), "50Gi");
    assert!(size_alone.storage_class.is_none());
    assert!(charter(&[]).unwrap().database_volume.is_none());

    for (args, why) in [
        (&[SIZE, "a lot"][..], "is not a quantity"),
        (&[SIZE, "500Mi"][..], "smaller than 1Gi"),
        (
            &[CLASS, "Standard_RWO"][..],
            "is not the name of a StorageClass",
        ),
    ] {
        let stderr = charter(args).unwrap_err();
        assert!(stderr.contains(why), "{args:?}: {stderr}");
    }
}

/// While this release serves no model, a charter for models is not written.
#[test]
fn a_charter_for_models_is_refused_until_they_are_served() {
    if tenir_charter::models::SERVED {
        return;
    }
    let repo = tempfile::tempdir().unwrap();
    let out = init(
        repo.path(),
        &["--cluster", "lab", "--ops", "avery", "--for", "models"],
    );
    assert_eq!(out.status.code(), Some(1));
    let said = String::from_utf8(out.stderr).unwrap();
    let why = " does not serve models yet, so nothing was changed\n";
    assert!(said.ends_with(why), "{said}");
    assert_eq!(tree(repo.path()), BTreeMap::new());
}

/// `--for tasks` is what `init` does without it.
#[test]
fn a_charter_for_tasks_is_the_one_without_the_flag() {
    let [plain, named] = [&[][..], &["--for", "tasks"]].map(|flag| {
        let repo = tempfile::tempdir().unwrap();
        let out = init(
            repo.path(),
            &[&["--cluster", "lab", "--ops", "avery"], flag].concat(),
        );
        assert!(out.status.success());
        tree(repo.path())
    });
    assert_eq!(plain, named);
}
