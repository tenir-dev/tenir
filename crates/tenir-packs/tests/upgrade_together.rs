// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A release that moves several components moves them one at a time. A
//! component whose turn has not come keeps the files the record holds, at the
//! version the record holds, and nothing else may be at a version that the
//! release does not pin.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use tenir_packs::Index;
use tenir_packs::render::{
    ArgoCd, Mismatch, check, check_change, check_change_reverting, render, render_with,
};
use tenir_record::{Name, Snapshot};

type Files = BTreeMap<String, Vec<u8>>;

const PLATFORM: &str = "platform/lab/platform.yaml";
const NOTES: &str = "platform/lab/REBUILD.md";
const POOL: &str = "platform/lab/system/tenir-workers/workerpool.yaml";
/// What the record is at, and what the next release pins.
const AT: &str = "v1.0.0";
const NEXT: &str = "v1.1.0";
const AT_AX: &str = "28c414720e32";
const NEXT_AX: &str = "abcdef012345";
const START: &str = "0123456789abcdef0123456789abcdef01234567";

fn lab() -> Name {
    Name::new("lab").unwrap()
}

/// The record of a platform that this release built.
fn built() -> Files {
    fn walk(root: &Path, dir: &Path, out: &mut Files) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let relative = path.strip_prefix(root).unwrap();
                let relative = relative.to_string_lossy().replace('\\', "/");
                out.insert(relative, std::fs::read(&path).unwrap());
            }
        }
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees/built");
    let mut files = Files::new();
    walk(&root, &root, &mut files);
    merged(&files, &files, &Index::builtin().unwrap())
}

fn pack(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../packs")
        .join(name)
        .join("pack.yaml");
    std::fs::read_to_string(path).unwrap()
}

/// The next release's packs: Agent Substrate, its workers, AX and Tenir all
/// pinned at another version than this release's.
fn next_release() -> Index {
    let packs = [
        (
            "agent-substrate",
            pack("agent-substrate")
                .replace("  release: v1.0.0", &format!("  release: {NEXT}"))
                .replace(
                    "substrate-installer:v1.0.0@sha256:c2077e5d",
                    &format!("substrate-installer:{NEXT}@sha256:11111111"),
                ),
        ),
        (
            "worker-pool",
            pack("worker-pool")
                .replace("  release: v1.0.0", &format!("  release: {NEXT}"))
                .replace(
                    "ateworker-gvisor:v1.0.0@sha256:f8987236",
                    &format!("ateworker-gvisor:{NEXT}@sha256:22222222"),
                ),
        ),
        ("ax", pack("ax").replace(AT_AX, NEXT_AX)),
        ("tenir", pack("tenir").replace(&this_tenir(), "v99.0.0")),
    ];
    Index::builtin_with(packs.map(|(name, text)| (format!("{name}/pack.yaml"), text))).unwrap()
}

fn this_tenir() -> String {
    format!("v{}", env!("CARGO_PKG_VERSION"))
}

/// `files` with `edit` made to one component's entry in the platform file.
fn entry(files: &Files, component: &str, edit: impl Fn(&str) -> String) -> Files {
    let text = String::from_utf8(files[PLATFORM].clone()).unwrap();
    let start = text.find(&format!("  - name: {component}\n")).unwrap();
    let end = text[start + 4..]
        .find("\n  - name: ")
        .map_or(text.len(), |n| start + 4 + n + 1);
    let edited = edit(&text[start..end]);
    assert_ne!(
        edited,
        text[start..end],
        "the edit of {component} changes it"
    );
    let mut files = files.clone();
    let text = format!("{}{edited}{}", &text[..start], &text[end..]);
    files.insert(PLATFORM.into(), text.into_bytes());
    files
}

fn version(files: &Files, component: &str, from: &str, to: &str) -> Files {
    entry(files, component, |e| {
        e.replace(
            &format!("    version: {from}\n"),
            &format!("    version: {to}\n"),
        )
    })
}

/// `files` with `component` at `step` of its upgrade from `from` to `to`.
fn at_step(files: &Files, component: &str, from: &str, to: &str, step: &str) -> Files {
    entry(files, component, |e| {
        let e: String = e
            .lines()
            .filter(|l| !l.trim_start().starts_with("change:"))
            .map(|l| format!("{l}\n"))
            .collect();
        e.replace(
            &format!("    version: {from}\n"),
            &format!("    version: {from}\n    change: {{ phase: upgrade, target: {to}, step: {step}, entry: 20261201t090000-upgrade-{component}, from: {START} }}\n"),
        )
    })
}

/// `files` with `component`'s upgrade done.
fn done(files: &Files, component: &str, from: &str, to: &str) -> Files {
    entry(files, component, |e| {
        e.lines()
            .filter(|l| !l.trim_start().starts_with("change:"))
            .map(|l| format!("{l}\n"))
            .collect::<String>()
            .replace(
                &format!("    version: {from}\n"),
                &format!("    version: {to}\n"),
            )
    })
}

fn snapshot(files: &Files) -> Snapshot {
    let (snapshot, errors) = Snapshot::from_files(files.clone());
    assert!(errors.is_empty(), "{errors:#?}");
    snapshot
}

/// `files` with the tree they render to on the record `on`, as a change of
/// Tenir's merges it.
fn merged(on: &Files, files: &Files, packs: &Index) -> Files {
    let tree = render_with(&snapshot(files), &snapshot(on), &lab(), packs, &ArgoCd)
        .unwrap_or_else(|e| panic!("{e:#?}"));
    let mut next: Files = files
        .iter()
        .filter(|(p, _)| {
            !p.starts_with("platform/lab/") || *p == PLATFORM || p.contains("/patches/")
        })
        .map(|(p, b)| (p.clone(), b.clone()))
        .collect();
    next.extend(tree.files.into_iter().map(|(p, b)| (p.to_string(), b)));
    next
}

/// What the gate says of the change from `base` to `head`.
fn gate(base: &Files, head: &Files) -> Vec<Mismatch> {
    check_change(&snapshot(base), &snapshot(head), &next_release(), &ArgoCd)
}

/// Every record of the upgrade to the next release, in order, with what it is
/// at: each step of Agent Substrate's, the pool with it from the step that
/// rolls pools, then AX's.
fn upgrade() -> Vec<(String, Files)> {
    let packs = next_release();
    let mut last = built();
    let mut out = vec![("as built".to_owned(), last.clone())];
    let mut merge = |name: String, files: Files| {
        let next = merged(&last_of(&out), &files, &packs);
        out.push((name, next.clone()));
        next
    };
    for step in packs.get("agent-substrate").unwrap().upgrade_steps(AT) {
        let mut files = at_step(&last, "agent-substrate", AT, NEXT, step.id.as_str());
        if step.id.as_str() == "worker-pools" {
            files = version(&files, "tenir-workers", AT, NEXT);
        }
        last = merge(format!("agent-substrate {}", step.id), files);
    }
    last = merge(
        "agent-substrate done".into(),
        done(&last, "agent-substrate", AT, NEXT),
    );
    for step in packs.get("ax").unwrap().upgrade_steps(AT_AX) {
        let files = at_step(&last, "ax", AT_AX, NEXT_AX, step.id.as_str());
        last = merge(format!("ax {}", step.id), files);
    }
    merge("ax done".into(), done(&last, "ax", AT_AX, NEXT_AX));
    out
}

fn last_of(records: &[(String, Files)]) -> Files {
    records.last().unwrap().1.clone()
}

/// The files of one component.
fn of(files: &Files, component: &str) -> Files {
    let dir = format!("platform/lab/system/{component}/");
    files
        .iter()
        .filter(|(p, _)| p.starts_with(&dir))
        .map(|(p, b)| (p.clone(), b.clone()))
        .collect()
}

fn text(files: &Files, path: &str) -> String {
    String::from_utf8(files[path].clone()).unwrap()
}

#[test]
fn every_step_renders_what_is_its_own_and_the_gate_takes_it() {
    let records = upgrade();
    let (_, began) = &records[0];
    let mut pool_moved = false;
    let mut ax_began = false;
    for pair in records.windows(2) {
        let ((_, before), (name, after)) = (&pair[0], &pair[1]);
        let mismatches = gate(before, after);
        assert!(mismatches.is_empty(), "{name}: {mismatches:#?}");
        let alone = check(&snapshot(after), &next_release(), &ArgoCd);
        assert!(alone.is_empty(), "{name}: {alone:#?}");
        pool_moved |= name.ends_with(" worker-pools");
        ax_began |= name.starts_with("ax ");
        if !pool_moved {
            assert_eq!(
                of(after, "tenir-workers"),
                of(began, "tenir-workers"),
                "{name}"
            );
        }
        assert_eq!(
            text(after, POOL).contains("sha256:22222222"),
            pool_moved,
            "{name}"
        );
        if !ax_began {
            assert_eq!(of(after, "ax"), of(began, "ax"), "{name}");
        }
    }
    // The end is what a new install of the next release renders.
    let end = last_of(&records);
    let mut new = version(began, "agent-substrate", AT, NEXT);
    new = version(&new, "tenir-workers", AT, NEXT);
    new = version(&new, "ax", AT_AX, NEXT_AX);
    let new = merged(&new, &new, &next_release());
    assert_eq!(end, new);
}

/// `REBUILD.md` names each component at the version its files are at, with
/// the AX CLI of the AX that is there.
#[test]
fn the_rebuild_notes_are_those_of_what_is_in_the_record() {
    let records = upgrade();
    let notes = |name: &str| {
        let (_, files) = records.iter().find(|(n, _)| n == name).unwrap();
        text(files, NOTES)
    };
    let part = |notes: &str, heading: &str| -> String {
        let start = notes
            .find(heading)
            .unwrap_or_else(|| panic!("{heading}: {notes}"));
        let rest = &notes[start..];
        rest.split("```\n").take(2).collect()
    };
    let before = notes("as built");
    let meanwhile = notes("agent-substrate api-server");
    let ax = format!("### ax {AT_AX} (ax pack)");
    assert_eq!(part(&meanwhile, &ax), part(&before, &ax));
    assert!(
        meanwhile.contains(&format!("### agent-substrate {NEXT} ")),
        "{meanwhile}"
    );
    assert!(
        meanwhile.contains(&format!("### tenir-workers {NEXT} ")),
        "{meanwhile}"
    );
    assert!(notes("ax done").contains(&format!("### ax {NEXT_AX} ")));
}

/// What a waiting component has in the record does not have to suit the next
/// release's pack: a parameter that it adds is filled at the component's move.
#[test]
fn a_waiting_component_needs_nothing_of_the_next_release_s_pack() {
    let began = built();
    let packs = Index::builtin_with([
        (
            "agent-substrate/pack.yaml".to_owned(),
            pack("agent-substrate").replace("  release: v1.0.0", &format!("  release: {NEXT}")),
        ),
        (
            "worker-pool/pack.yaml".to_owned(),
            pack("worker-pool")
                .replace("  release: v1.0.0", &format!("  release: {NEXT}"))
                .replace(
                    "  - name: workerCpu\n",
                    "  - name: added\n    change: { class: allocation, undo: revert }\n  - name: workerCpu\n",
                ),
        ),
    ])
    .unwrap();
    let head = at_step(&began, "agent-substrate", AT, NEXT, "certificates");
    let head = merged(&began, &head, &packs);
    assert_eq!(of(&head, "tenir-workers"), of(&began, "tenir-workers"));
}

/// An undo at any step brings back what was there, and the record as it was
/// renders to itself.
#[test]
fn an_undo_brings_back_what_was_there() {
    let records = upgrade();
    let packs = next_release();
    for (whole, came_from) in [
        ("agent-substrate ", "as built"),
        ("ax ", "agent-substrate done"),
    ] {
        let (_, began) = records.iter().find(|(n, _)| n == came_from).unwrap();
        for (name, files) in records
            .iter()
            .filter(|(n, _)| n.starts_with(whole) && !n.ends_with(" done"))
        {
            let from = snapshot(began);
            let mismatches =
                check_change_reverting(&snapshot(files), &from, &packs, &ArgoCd, &|revision| {
                    (revision == START).then(|| from.clone())
                });
            assert!(mismatches.is_empty(), "{name}: {mismatches:#?}");
            let mut again = merged(began, began, &packs);
            // What the cluster needs is this release's to say. The commands
            // are those of what is in the record.
            let commands = |files: &Files| {
                let notes = text(files, NOTES);
                notes[notes.find("\n## Build\n").unwrap()..].to_owned()
            };
            assert_eq!(commands(&again), commands(began), "{name}");
            again.insert(NOTES.into(), began[NOTES].clone());
            assert!(&again == began, "{name}");
        }
    }
}

/// Tenir moves itself first. The next release renders the second step of that
/// move, when nothing else is at its versions yet.
#[test]
fn tenir_moves_itself_to_a_release_that_moves_everything_else() {
    let this = Index::builtin().unwrap();
    let mut with_tenir = built();
    let mut platform = text(&with_tenir, PLATFORM);
    platform.push_str(&format!(
        "  - name: tenir\n    pack: tenir\n    version: {}\n    parameters:\n      image: ghcr.io/tenir-dev/tenir:0.1.0@sha256:{}\n      recordRepository: https://github.com/acme/record.git\n    reason: Ops set the keeper up to carry it.\n",
        this_tenir(),
        "1".repeat(64),
    ));
    with_tenir.insert(PLATFORM.into(), platform.into_bytes());
    let began = merged(&with_tenir, &with_tenir, &this);
    let image = at_step(&began, "tenir", &this_tenir(), "v99.0.0", "image");
    let image = entry(&image, "tenir", |e| {
        e.replace(&"1".repeat(64), &"2".repeat(64))
    });
    let image = merged(&began, &image, &this);
    let keeper = at_step(&image, "tenir", &this_tenir(), "v99.0.0", "keeper");
    let keeper = merged(&image, &keeper, &next_release());
    let mismatches = gate(&image, &keeper);
    assert!(mismatches.is_empty(), "{mismatches:#?}");
    assert!(
        text(&keeper, "platform/lab/system/tenir/keeper.yaml").contains("pack at v99.0.0"),
        "Tenir's own files are the next release's"
    );
    for waits in ["agent-substrate", "tenir-workers", "ax"] {
        assert_eq!(of(&keeper, waits), of(&began, waits), "{waits}");
    }
    let end = done(&keeper, "tenir", &this_tenir(), "v99.0.0");
    let end = merged(&keeper, &end, &next_release());
    let mismatches = gate(&keeper, &end);
    assert!(mismatches.is_empty(), "{mismatches:#?}");
}

/// The gate refuses the platform file of `head` as one it cannot render.
fn refused(what: &str, base: &Files, head: &Files) {
    let mismatches = gate(base, head);
    assert!(
        mismatches.iter().any(|m| m.path == PLATFORM
            && m.message.contains("cannot be rendered")
            && m.message.contains("pack pins")),
        "{what}: {mismatches:#?}"
    );
}

/// `files` with every file of `component` saying it is of `to`, as someone
/// who writes the files by hand would have it.
fn forged(files: &Files, component: &str, from: &str, to: &str) -> Files {
    let mut files = files.clone();
    for (path, bytes) in of(&files, component) {
        let text = String::from_utf8(bytes).unwrap().replace(from, to);
        files.insert(path, text.into_bytes());
    }
    files
}

#[test]
fn no_one_brings_in_a_version_that_the_release_does_not_pin() {
    let records = upgrade();
    for (name, base) in &records {
        for (component, at) in [
            ("agent-substrate", [AT, NEXT]),
            ("tenir-workers", [AT, NEXT]),
            ("ax", [AT_AX, NEXT_AX]),
        ] {
            let entry_at = snapshot(base).platforms[&lab()]
                .component(component)
                .unwrap()
                .clone();
            if entry_at.change.is_some() {
                continue;
            }
            assert!(at.contains(&entry_at.version.as_str()));
            // A version that neither the record nor the release has, newer or
            // older than the record's, in platform.yaml alone and with every
            // file rewritten to match.
            for other in ["v9.9.9", "v0.9.0", "0123456789ab"] {
                let head = version(base, component, &entry_at.version, other);
                refused(&format!("{name}: {component} {other}"), base, &head);
                let head = forged(&head, component, &entry_at.version, other);
                refused(&format!("{name}: {component} {other}, forged"), base, &head);
            }
        }
    }
}

/// Once a component has moved, the version it moved from is one that neither
/// the release pins nor the record has.
#[test]
fn no_one_takes_a_component_back_by_hand() {
    let records = upgrade();
    let (_, began) = &records[0];
    for (component, at, next, moved_at) in [
        ("tenir-workers", AT, NEXT, "agent-substrate api-server"),
        ("tenir-workers", AT, NEXT, "ax done"),
        ("agent-substrate", AT, NEXT, "ax done"),
        ("ax", AT_AX, NEXT_AX, "ax done"),
    ] {
        let (_, base) = records.iter().find(|(n, _)| n == moved_at).unwrap();
        let mut head = version(base, component, next, at);
        refused(&format!("{component} back at {moved_at}"), base, &head);
        // With the files it had then, too.
        head.retain(|p, _| !of(base, component).contains_key(p));
        head.extend(of(began, component));
        refused(&format!("{component} back, files too"), base, &head);
    }
    // Nor does taking the marker of a change away.
    let (_, base) = records
        .iter()
        .find(|(n, _)| n == "agent-substrate controller")
        .unwrap();
    let head = done(base, "agent-substrate", "none", "none");
    refused("a change dropped by hand", base, &head);
    // Nor a change whose target is no pin.
    let head = entry(base, "agent-substrate", |e| {
        e.replace(&format!("target: {NEXT}"), "target: v9.9.9")
    });
    refused("a change to an unpinned target", base, &head);
}

/// What waits is kept whole: its entry, its files and its patches.
#[test]
fn nothing_of_a_waiting_component_changes() {
    const PATCH: &str = "platform/lab/patches/pool.yaml";
    let base = built();
    let packs = next_release();
    let head = entry(&base, "tenir-workers", |e| e.replace("size: 2", "size: 3"));
    refused("another size", &base, &head);
    let head = entry(&base, "tenir-workers", |e| {
        e.replace("pack: worker-pool", "pack: ax")
    });
    refused("another pack", &base, &head);
    // A second component at the waiting one's version is not the record's.
    let mut head = base.clone();
    let again = format!(
        "{}  - name: more-workers\n    pack: worker-pool\n    version: {AT}\n    parameters: {{ size: 2, workerCpu: \"1\", workerMemory: 2Gi }}\n    reason: r\n",
        text(&base, PLATFORM)
    );
    head.insert(PLATFORM.into(), again.into_bytes());
    for (path, bytes) in of(&base, "tenir-workers") {
        head.insert(path.replace("/tenir-workers/", "/more-workers/"), bytes);
    }
    refused("a second pool", &base, &head);

    let file = |change: &dyn Fn(&mut Files)| {
        let mut head = base.clone();
        change(&mut head);
        gate(&base, &head)
    };
    let edited = file(&|f| f.get_mut(POOL).unwrap().extend_from_slice(b"# by hand\n"));
    assert!(edited.iter().any(|m| m.path == POOL), "{edited:#?}");
    let gone = file(&|f| {
        f.remove(POOL);
    });
    assert!(gone.iter().any(|m| m.path == POOL), "{gone:#?}");
    let more = POOL.replace("workerpool", "more");
    let added = file(&|f| {
        f.insert(more.clone(), f[POOL].clone());
    });
    assert!(added.iter().any(|m| m.path == more), "{added:#?}");

    // A patch is part of the files it changes, and no render brings it in.
    let patch = "target: tenir-workers/WorkerPool/tenir-workers\npatch:\n  - { op: replace, path: /spec/replicas, value: 9 }\n";
    let mut patched = base.clone();
    patched.insert(PATCH.into(), patch.as_bytes().to_vec());
    let found = gate(&base, &patched);
    assert!(
        found
            .iter()
            .any(|m| m.path == PATCH && m.message.contains("waits for its move")),
        "{found:#?}"
    );
    // One that the record has stays, and goes on with the component.
    let had = merged(&patched, &patched, &Index::builtin().unwrap());
    let head = merged(
        &had,
        &at_step(&had, "agent-substrate", AT, NEXT, "pause"),
        &packs,
    );
    assert!(gate(&had, &head).is_empty(), "{:#?}", gate(&had, &head));
    assert!(text(&head, POOL).contains("replicas: 9"));
    let mut head = had.clone();
    head.remove(PATCH);
    let found = gate(&had, &head);
    assert!(found.iter().any(|m| m.path == PATCH), "{found:#?}");
    let moved = version(&had, "tenir-workers", AT, NEXT);
    let moved = merged(&had, &moved, &packs);
    assert!(text(&moved, POOL).contains("replicas: 9"));
    assert!(text(&moved, POOL).contains("sha256:22222222"));
}

/// Files on main that claim another version or pack, as a hand edit past the
/// gate leaves them, let in no entry that says the same.
#[test]
fn files_that_claim_a_version_do_not_bring_it_in() {
    let began = built();
    let base = forged(&began, "tenir-workers", AT, "v9.9.9");
    refused(
        "a version that main's files claim",
        &base,
        &version(&base, "tenir-workers", AT, "v9.9.9"),
    );
    let base = forged(&began, "tenir-workers", "worker-pool pack", "ax pack");
    let head = entry(&base, "tenir-workers", |e| {
        e.replace("pack: worker-pool", "pack: ax")
    });
    refused("a pack that main's files claim", &base, &head);
    // A change under way on main ends in its own way, also while the files
    // still are as it found them.
    let base = at_step(&began, "ax", AT_AX, NEXT_AX, "pause");
    refused("a change dropped at its start", &base, &began);
}

/// A record alone, as `tenir render` reads it, says by its files what version
/// they are of.
#[test]
fn a_record_whose_files_are_of_another_version_does_not_render() {
    let base = built();
    for other in ["v9.9.9", "v0.9.0", "v1.0.00"] {
        let head = version(&base, "tenir-workers", AT, other);
        let errors = render(&snapshot(&head), &lab(), &next_release(), &ArgoCd).unwrap_err();
        assert!(
            errors.iter().any(|e| e.message.contains("pack pins")),
            "{errors:#?}"
        );
    }
    // Nor does one with no files to keep.
    let mut head = base.clone();
    head.retain(|p, _| !of(&base, "tenir-workers").contains_key(p));
    assert!(render(&snapshot(&head), &lab(), &next_release(), &ArgoCd).is_err());
}
