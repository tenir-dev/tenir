// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! An upgrade moves each file at the step that renders it. Until then the
//! file stays as it was committed, since a release renders only its own
//! versions, and the gate holds a change to that.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use tenir_packs::Index;
use tenir_packs::model::PlatformCheckKind;
use tenir_packs::render::{ArgoCd, check_change, render};
use tenir_record::{Name, Snapshot, UndoKind};

fn built() -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let relative = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(relative, std::fs::read(&path).unwrap());
            }
        }
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees/built");
    let mut files = BTreeMap::new();
    walk(&root, &root, &mut files);
    files
}

const SERVER: &str = "platform/lab/system/ax/server.yaml";
const POSTGRES: &str = "platform/lab/system/ax/postgres.yaml";

/// The built tree with a component under upgrade at `step`, from `from` to
/// the version it is at, and AX's committed server file marked as older.
fn upgrading(component: &str, at: &str, from: &str, step: &str) -> Snapshot {
    let mut files = built();
    let text = String::from_utf8(files["platform/lab/platform.yaml"].clone()).unwrap();
    let entry = text
        .find(&format!("  - name: {component}\n"))
        .expect("the component's entry");
    let version = format!("    version: {at}\n");
    let line = entry + text[entry..].find(&version).expect("its version");
    let platform = format!(
        "{}    version: {from}\n    change: {{ phase: upgrade, target: {at}, step: {step}, entry: 20261201t090000-upgrade-{component} }}\n{}",
        &text[..line],
        &text[line + version.len()..]
    );
    files.insert("platform/lab/platform.yaml".into(), platform.into_bytes());
    files
        .get_mut(SERVER)
        .unwrap()
        .extend_from_slice(b"# the older commit's server\n");
    let (snapshot, _) = Snapshot::from_files(files);
    snapshot
}

fn tree(record: &Snapshot) -> BTreeMap<String, Vec<u8>> {
    render(
        record,
        &Name::new("lab").unwrap(),
        &Index::builtin().unwrap(),
        &ArgoCd,
    )
    .unwrap()
    .files
    .into_iter()
    .map(|(path, bytes)| (path.to_string(), bytes))
    .collect()
}

#[test]
fn ax_s_server_stays_as_committed_until_its_step_and_moves_there() {
    let paused = upgrading("ax", "28c414720e32", "0123456789ab", "pause");
    let files = tree(&paused);
    assert_eq!(
        files[SERVER], paused.files[SERVER],
        "the pause step keeps the server as committed"
    );

    let moved = upgrading("ax", "28c414720e32", "0123456789ab", "server");
    let files = tree(&moved);
    assert_eq!(
        files[SERVER],
        built()[SERVER],
        "the server step renders the server at the target"
    );
}

/// A release that moves AX's database moves it once no run is running, which
/// is what the pause step waits for, and waits for it before AX's server moves.
#[test]
fn ax_s_database_moves_after_the_runs_have_ended() {
    let pack = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packs/ax/pack.yaml"),
    )
    .unwrap()
    .replace(
        "postgres:17-alpine@sha256:a77aa70e",
        "postgres:17-alpine@sha256:33333333",
    );
    let packs = Index::builtin_with([("ax/pack.yaml".to_owned(), pack)]).unwrap();
    let ax = packs.get("ax").unwrap();
    let steps = ax.upgrade_steps("0123456789ab");
    let mut moved_at = Vec::new();
    for step in &steps {
        let record = upgrading("ax", "28c414720e32", "0123456789ab", step.id.as_str());
        let tree = render(&record, &Name::new("lab").unwrap(), &packs, &ArgoCd).unwrap();
        let text = tree
            .files
            .iter()
            .find(|(path, _)| path.to_string() == POSTGRES)
            .map(|(_, bytes)| String::from_utf8_lossy(bytes).into_owned())
            .unwrap();
        if text.contains("sha256:33333333") {
            moved_at.push(step.id.as_str());
        } else {
            assert_eq!(text.as_bytes(), record.files[POSTGRES], "{}", step.id);
        }
    }
    let ids: Vec<&str> = steps.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(
        &ids[..4],
        ["pause", "backup-database", "database", "server"]
    );
    assert_eq!(moved_at, &ids[2..], "from the database step on");
    let checks: Vec<&str> = steps[2].checks.iter().map(|c| c.as_str()).collect();
    assert_eq!(checks, ["password", "database"]);
    assert_eq!(
        steps[2].undo,
        UndoKind::Restore,
        "a new PostgreSQL may change the data: the backup takes it back"
    );
}

/// AX's upgrade backs its database up as Agent Substrate's does: a step
/// whose Job dumps PostgreSQL onto a volume that outlives the upgrade, after
/// the runs have ended and before the database or the server moves. A
/// restore undoes that step and every one after it.
#[test]
fn ax_s_upgrade_backs_the_database_up_before_the_database_and_the_server_move() {
    use tenir_packs::model::Action;
    let packs = Index::builtin().unwrap();
    let ax = packs.get("ax").unwrap();
    let steps = ax.upgrade_steps("0123456789ab");
    let ids: Vec<&str> = steps.iter().map(|s| s.id.as_str()).collect();
    let at = |id: &str| {
        ids.iter()
            .position(|s| *s == id)
            .unwrap_or_else(|| panic!("AX's upgrade has no {id} step: {ids:?}"))
    };
    let backup = at("backup-database");
    assert!(at("pause") < backup, "the runs end first: {ids:?}");
    assert!(backup < at("database"), "{ids:?}");
    assert!(backup < at("server"), "{ids:?}");
    let step = steps[backup];
    assert_eq!(step.action, Some(Action::BackupDatabase));
    assert_eq!(step.renders, ["upgrade-backup.yaml"]);
    let checks: Vec<&str> = step.checks.iter().map(|c| c.as_str()).collect();
    assert_eq!(checks, ["backup-done"]);
    for step in &steps[backup..] {
        assert_eq!(step.undo, UndoKind::Restore, "{}", step.id);
    }
    for step in &steps[..backup] {
        assert_eq!(
            step.undo,
            UndoKind::Revert,
            "{}: nothing has changed the data yet",
            step.id
        );
    }
    let move_rule = ax.moves.of("28c414720e32", "0123456789ab");
    assert_eq!(move_rule.undo, UndoKind::Restore, "a move between commits");

    let lab = Name::new("lab").unwrap();
    let record = upgrading("ax", "28c414720e32", "0123456789ab", "backup-database");
    let component = record.platforms[&lab].component("ax").unwrap();
    let filled = tenir_packs::render::checks(&lab, component, ax).unwrap();
    let done = filled.iter().find(|c| c.id.as_str() == "backup-done");
    assert!(
        matches!(
            done.map(|c| &c.check),
            Some(PlatformCheckKind::JobComplete { namespace, name })
                if namespace == "ax-system" && name == "ax-upgrade-backup"
        ),
        "the step waits for its Job: {done:?}"
    );
}

#[test]
fn ax_s_backup_step_renders_its_job_and_nothing_else() {
    const BACKUP: &str = "platform/lab/system/ax/upgrade-backup.yaml";
    let paused = tree(&upgrading("ax", "28c414720e32", "0123456789ab", "pause"));
    assert!(!paused.contains_key(BACKUP));
    let backup = tree(&upgrading(
        "ax",
        "28c414720e32",
        "0123456789ab",
        "backup-database",
    ));
    const NOTES: &str = "platform/lab/REBUILD.md";
    let changed: std::collections::BTreeSet<&str> = paused
        .keys()
        .chain(backup.keys())
        .filter(|path| paused.get(*path) != backup.get(*path))
        .map(String::as_str)
        .collect();
    assert_eq!(
        changed,
        [NOTES, BACKUP].into(),
        "neither the database nor the server moves at the backup step"
    );
    let notes = String::from_utf8_lossy(&backup[NOTES]);
    assert!(
        notes.contains(&format!(
            "kubectl apply --server-side --force-conflicts -f {BACKUP}"
        )),
        "the rebuild notes apply what the step adds: {notes}"
    );

    let text = String::from_utf8_lossy(&backup[BACKUP]).into_owned();
    let object = |kind: &str| {
        text.split("\n---\n")
            .find(|o| o.contains(&format!("kind: {kind}\n")))
            .unwrap_or_else(|| panic!("the backup's {kind}: {text}"))
            .to_owned()
    };
    let volume = object("PersistentVolumeClaim");
    assert!(
        volume.contains("Prune=false"),
        "the dump outlives the upgrade"
    );
    // Once the move is done the record no longer renders the volume, which
    // stays for ops: Argo CD must not count it out of sync.
    assert!(
        volume.contains("argocd.argoproj.io/compare-options: IgnoreExtraneous"),
        "{volume}"
    );
    assert!(
        volume.contains("storage: 10Gi"),
        "as large as the database's volume, where the dump is written first: {volume}"
    );
    let job = object("Job");
    assert!(job.contains("  name: ax-upgrade-backup\n"), "{job}");
    assert!(job.contains("  namespace: ax-system\n"), "{job}");
    assert!(
        job.contains("  backoffLimit: 0\n"),
        "a dump is not tried again: {job}"
    );
    assert!(
        job.contains("- ax-postgres-0\n")
            && job.contains("- pg_dump\n")
            && job.contains("- --username=ax\n"),
        "it dumps AX's database through its own socket, as AX's superuser: {job}"
    );
    assert!(
        job.contains("/kubectl:v1.37.0@sha256:5ed410eb"),
        "the same image as Agent Substrate's backup: {job}"
    );
    let role = object("Role");
    assert!(
        role.matches("  - ax-postgres-0\n").count() == 2
            && role.contains("  - pods/exec\n")
            && role.matches("resourceNames:").count() == 2,
        "it may only run a command in the database's pod: {role}"
    );

    let done = Snapshot::from_files(built()).0;
    assert!(
        !tree(&done).contains_key(BACKUP),
        "the record renders the backup only during the move"
    );
}

#[test]
fn agent_substrate_s_upgrade_jobs_join_at_their_steps() {
    let record = upgrading("agent-substrate", "v1.0.1", "v1.0.0", "node-agent");
    let files = tree(&record);
    let jobs: Vec<&str> = files
        .keys()
        .filter_map(|p| p.strip_prefix("platform/lab/system/agent-substrate/upgrade-"))
        .collect();
    assert_eq!(
        jobs,
        ["certificates.yaml", "node-agent.yaml", "settings.yaml"],
        "{jobs:?}"
    );

    let done = Snapshot::from_files(built()).0;
    assert!(
        !tree(&done)
            .keys()
            .any(|p| p.contains("/agent-substrate/upgrade-")),
        "once the upgrade is done its Jobs go"
    );
}

#[test]
fn the_gate_holds_a_file_the_upgrade_has_not_reached() {
    let packs = Index::builtin().unwrap();
    let base = upgrading("ax", "28c414720e32", "0123456789ab", "pause");

    let mut files = base.files.clone();
    files
        .get_mut(SERVER)
        .unwrap()
        .extend_from_slice(b"# changed in the pull request\n");
    let (tampered, _) = Snapshot::from_files(files);
    let mismatches = check_change(&base, &tampered, &packs, &ArgoCd);
    assert!(
        mismatches.iter().any(|m| m.path == SERVER),
        "{mismatches:#?}"
    );

    let mismatches = check_change(&base, &base, &packs, &ArgoCd);
    assert!(
        !mismatches.iter().any(|m| m.path == SERVER),
        "{mismatches:#?}"
    );
}

const POOL: &str = "platform/lab/system/tenir-workers/workerpool.yaml";

fn rolled_for(record: &Snapshot) -> String {
    let files = tree(record);
    let text = String::from_utf8_lossy(&files[POOL]).into_owned();
    text.lines()
        .find_map(|l| l.trim().strip_prefix("tenir.dev/rolled-for: "))
        .unwrap_or_else(|| panic!("the pool names the release it rolled for:\n{text}"))
        .to_owned()
}

#[test]
fn the_pools_roll_at_agent_substrate_s_worker_pools_step() {
    let before = upgrading("agent-substrate", "v1.0.1", "v1.0.0", "pause");
    assert_eq!(rolled_for(&before), "agent-substrate v1.0.0");
    let rolling = upgrading("agent-substrate", "v1.0.1", "v1.0.0", "worker-pools");
    assert_eq!(rolled_for(&rolling), "agent-substrate v1.0.1");
    let done = Snapshot::from_files(built()).0;
    assert_eq!(rolled_for(&done), "agent-substrate v1.0.1");
}

/// The step's check asks for the mark that the renderer puts on the pool, and
/// the mark is a template's: the pool's workers roll for it.
#[test]
fn the_worker_pools_step_checks_for_the_mark_on_the_pool() {
    use tenir_packs::model::PlatformCheckKind;
    let packs = Index::builtin().unwrap();
    let pack = packs.get("agent-substrate").unwrap();
    let rolling = upgrading("agent-substrate", "v1.0.1", "v1.0.0", "worker-pools");
    let lab = Name::new("lab").unwrap();
    let component = rolling.platforms[&lab]
        .component("agent-substrate")
        .unwrap();
    let step = pack
        .steps
        .upgrade
        .iter()
        .find(|s| s.id.as_str() == "worker-pools")
        .unwrap();
    let checks = tenir_packs::render::checks(&lab, component, pack).unwrap();
    let found: Vec<&str> = checks
        .iter()
        .filter(|c| step.checks.contains(&c.id))
        .map(|c| match &c.check {
            PlatformCheckKind::PoolsRolled { to } => to.as_str(),
            other => panic!("a pool that is ready may not have rolled: {other:?}"),
        })
        .collect();
    assert_eq!(found, [rolled_for(&rolling)]);
}

#[test]
fn an_upgrade_backs_the_database_up_at_its_backup_step() {
    const BACKUP: &str = "platform/lab/system/agent-substrate/upgrade-backup.yaml";
    let backup = upgrading("agent-substrate", "v1.0.1", "v1.0.0", "backup");
    let files = tree(&backup);
    let text = String::from_utf8_lossy(&files[BACKUP]).into_owned();
    assert!(text.contains("pg_dump"), "{text}");
    assert!(
        text.contains("Prune=false"),
        "the dump outlives the upgrade"
    );
    // Once the move is done the record no longer renders the volume, which
    // stays for ops: Argo CD must not count it out of sync, or every later
    // step waits for an application that never reports synced.
    let volume = text
        .split("\n---\n")
        .find(|o| o.contains("kind: PersistentVolumeClaim"))
        .unwrap_or_else(|| panic!("the backup's volume: {text}"));
    assert!(
        volume.contains("argocd.argoproj.io/compare-options: IgnoreExtraneous"),
        "{volume}"
    );
    assert!(
        !tree(&Snapshot::from_files(built()).0).contains_key(BACKUP),
        "the record renders the backup only during the move"
    );
    assert!(
        text.contains("pods/exec") && text.contains("--username=postgres"),
        "it dumps through the database's own socket: {text}"
    );

    let before = upgrading("agent-substrate", "v1.0.1", "v1.0.0", "worker-pools");
    assert!(!tree(&before).contains_key(BACKUP));
}

/// Upstream asks for a backup before every upgrade, a patch's too. No pack
/// leaves a step out of a move within one minor release.
#[test]
fn a_move_within_one_minor_release_takes_every_step() {
    let packs = Index::builtin().unwrap();
    let pack = packs.get("agent-substrate").unwrap();
    let ids = |from| -> Vec<String> {
        pack.upgrade_steps(from)
            .iter()
            .map(|s| s.id.to_string())
            .collect()
    };
    assert_eq!(ids("v1.0.0"), ids("v0.9.0"));
    assert!(ids("v1.0.0").contains(&"backup".to_owned()));
}

/// A step that a pack marks `minorOnly` is left out of a move within one
/// minor release, and of no other.
#[test]
fn a_step_for_a_new_minor_release_alone_is_left_out_of_a_patch() {
    let pack = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../packs/agent-substrate/pack.yaml"),
    )
    .unwrap()
    .replace(
        "    - id: backup\n",
        "    - id: backup\n      minorOnly: true\n",
    );
    let packs = Index::builtin_with([("agent-substrate/pack.yaml".to_owned(), pack)]).unwrap();
    let pack = packs.get("agent-substrate").unwrap();
    let backs_up = |from| {
        pack.upgrade_steps(from)
            .iter()
            .any(|s| s.id.as_str() == "backup")
    };
    assert!(!backs_up("v1.0.0"));
    assert!(backs_up("v0.9.0"));
}
