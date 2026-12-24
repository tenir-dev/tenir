// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Fetches from a stand-in of the hub, into a folder of this machine.

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::PathBuf;
use std::sync::Mutex;

use tenir_packs::render::model::FETCH_DONE;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

use super::*;

const NAME: &str = "acme/tiny";
const COMMIT: &str = "9c925d64d72725edaf899c6cb9c377fd0709d9c5";
const FOLDER: &str = "9c925d64d727";
const OTHER: &str = "0123456789ab";
const TOKEN: &str = "a-token-that-no-line-shows";
const WEIGHTS: &str = "model.safetensors";
const MIB: usize = 1 << 20;

/// What the stand-in does once, instead of giving what it is asked for.
enum Deed {
    /// It sends this many bytes of the answer, and hangs up.
    Cut(usize),
    /// It sends this many bytes of the answer, and nothing after them.
    Stall(usize),
    /// This status, with this header.
    Says(u16, &'static str),
    /// Another content of the same size.
    Wrong,
}

#[derive(Default)]
struct State {
    /// The list as the hub gives it.
    list: String,
    files: BTreeMap<String, Vec<u8>>,
    deeds: BTreeMap<String, VecDeque<Deed>>,
    /// Each request: the file, or the whole path, and the byte it is from.
    asked: Vec<(String, u64)>,
}

/// The stand-in, with the volume beside it.
struct Stand {
    address: String,
    state: Arc<Mutex<State>>,
    volume: tempfile::TempDir,
    said: Mutex<Vec<String>>,
}

fn sha256(content: &[u8]) -> String {
    let hash = ring::digest::digest(&ring::digest::SHA256, content);
    hash.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

/// Bytes that differ from one place to the next.
fn content(len: usize) -> Vec<u8> {
    (0..len).map(|n| (n * 31 + n / 251) as u8).collect()
}

/// One entry of the hub's list. A file of weights is large, and the others
/// are small.
fn entry(path: &str, content: &[u8]) -> serde_json::Value {
    let mut blob = format!("blob {}\0", content.len()).into_bytes();
    blob.extend(content);
    let git = ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, &blob);
    let git: String = git.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    let mut entry =
        serde_json::json!({"type": "file", "oid": git, "size": content.len(), "path": path});
    if path.ends_with(".safetensors") {
        entry["lfs"] = serde_json::json!({ "oid": sha256(content) });
    }
    entry
}

impl Stand {
    async fn with(files: &[(&str, &[u8])]) -> Self {
        let list: Vec<_> = files.iter().map(|(path, c)| entry(path, c)).collect();
        let state = State {
            list: serde_json::to_string(&list).unwrap(),
            files: files
                .iter()
                .map(|(path, c)| ((*path).to_owned(), c.to_vec()))
                .collect(),
            ..State::default()
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let stand = Self {
            address: format!("http://{}", listener.local_addr().unwrap()),
            state: Arc::new(Mutex::new(state)),
            volume: tempfile::tempdir().unwrap(),
            said: Mutex::default(),
        };
        let state = Arc::clone(&stand.state);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(answer(stream, Arc::clone(&state)));
            }
        });
        stand
    }

    /// A small model, with weights of this size.
    async fn of(weights: usize) -> Self {
        Self::with(&[
            ("config.json", b"{}"),
            (WEIGHTS, &content(weights)),
            ("README.md", b"not fetched"),
        ])
        .await
    }

    fn does(&self, file: &str, deeds: impl IntoIterator<Item = Deed>) {
        let mut state = self.state.lock().unwrap();
        state.deeds.entry(file.into()).or_default().extend(deeds);
    }

    /// What was asked for since the last time.
    fn asked(&self) -> Vec<(String, u64)> {
        let mut asked = std::mem::take(&mut self.state.lock().unwrap().asked);
        asked.sort();
        asked
    }

    fn asked_for(&self, file: &str) -> Vec<u64> {
        let asked = self.asked();
        let of_file = asked.iter().filter(|(path, _)| path == file);
        of_file.map(|(_, from)| *from).collect()
    }

    fn folder(&self) -> PathBuf {
        self.volume.path().join(FOLDER)
    }

    /// The names in the version's folder.
    fn holds(&self) -> Vec<String> {
        names(&self.folder())
    }

    async fn told(&self, source: &str, into: &str, keep: &[&str]) -> Result<(), Failed> {
        let keep: Vec<String> = keep.iter().map(|k| (*k).to_owned()).collect();
        let asked = Asked {
            source,
            into,
            keep: &keep,
            volume: self.volume.path(),
            token: Some(TOKEN),
        };
        let ended = fetch_from(
            asked,
            |hub| hub.at(&self.address),
            Duration::from_millis(1),
            |line| self.said.lock().unwrap().push(line.to_owned()),
        )
        .await;
        let mut lines = self.said.lock().unwrap().join("\n");
        if let Err(failed) = &ended {
            lines.push_str(&failed.line());
            assert!(!failed.why.contains('\n'), "{failed:?}");
        }
        assert!(
            !lines.contains(TOKEN) && !lines.contains(&self.address),
            "{lines}"
        );
        ended
    }

    async fn fetch(&self) -> Result<(), Failed> {
        let source = format!("hf://{NAME}:{COMMIT}");
        let into = self.folder().display().to_string();
        self.told(&source, &into, &[FOLDER]).await
    }

    async fn fails(&self) -> Kind {
        let failed = self.fetch().await.unwrap_err();
        assert!(!self.folder().join(FETCH_DONE).exists(), "{failed:?}");
        failed.kind
    }

    fn log(&self) -> String {
        self.said.lock().unwrap().join("\n")
    }
}

fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// Reads one request and answers it, and closes the connection.
async fn answer(mut stream: TcpStream, state: Arc<Mutex<State>>) {
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        if stream.read(&mut byte).await.unwrap_or(0) == 0 {
            return;
        }
        request.push(byte[0]);
    }
    let request = String::from_utf8(request).unwrap().to_ascii_lowercase();
    let path = request.split(' ').nth(1).unwrap().to_owned();
    let from = request
        .lines()
        .find_map(|l| l.strip_prefix("range: bytes="))
        .map(|range| range.split_once('-').unwrap().0.parse::<usize>().unwrap());
    let resolve = format!("/{NAME}/resolve/{COMMIT}/");
    let file = path.strip_prefix(&resolve).unwrap_or("list").to_owned();
    let (mut body, deed) = {
        let mut state = state.lock().unwrap();
        state.asked.push((file.clone(), from.unwrap_or(0) as u64));
        let body = if file == "list" {
            state.list.clone().into_bytes()
        } else {
            state.files[&file].clone()
        };
        let deed = state.deeds.get_mut(&file).and_then(VecDeque::pop_front);
        (body, deed)
    };
    let size = body.len();
    let mut head = match from {
        None => "HTTP/1.1 200 OK\r\n".to_owned(),
        Some(from) => {
            body.drain(..from);
            format!(
                "HTTP/1.1 206 Partial Content\r\ncontent-range: bytes {from}-{}/{size}\r\n",
                size - 1
            )
        }
    };
    let mut sent = body.len();
    let len = body.len();
    let mut stalls = false;
    match deed {
        None => {}
        Some(Deed::Cut(n)) => sent = n,
        Some(Deed::Stall(n)) => (sent, stalls) = (n, true),
        Some(Deed::Wrong) => body[len / 2] ^= 1,
        Some(Deed::Says(status, header)) => {
            sent = 0;
            head = format!("HTTP/1.1 {status} No\r\n{header}\r\n");
        }
    }
    let len = if head.contains(" No\r\n") { 0 } else { len };
    let head = format!("{head}content-length: {len}\r\nconnection: close\r\n\r\n");
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(&body[..sent]).await;
    let _ = stream.flush().await;
    if stalls {
        std::future::pending::<()>().await;
    }
}

#[tokio::test]
async fn a_model_s_files_are_fetched_and_the_last_one_says_so() {
    let index = br#"{"weight_map":{"a":"m-1.safetensors","b":"m-2.safetensors"}}"#;
    let (one, two) = (content(3 * MIB + 7), content(MIB));
    let stand = Stand::with(&[
        ("config.json", b"{}"),
        (INDEX, index),
        ("m-1.safetensors", &one),
        ("m-2.safetensors", &two),
        ("extra/tokens/vocab.txt", b"a b"),
        ("empty.txt", b""),
        ("chat_template.jinja", b"{{ x }}"),
        ("tokenizer.model", b"t"),
        // The same weights once more, code, a pickle and a page.
        ("consolidated.safetensors", &one),
        ("onnx/model.safetensors", &two),
        ("modeling.py", b"import os"),
        ("pytorch_model.bin", b"p"),
        ("README.md", b"# Tiny"),
    ])
    .await;
    stand.fetch().await.unwrap();
    assert_eq!(
        stand.holds(),
        [
            FETCH_DONE,
            "chat_template.jinja",
            "config.json",
            "empty.txt",
            "extra",
            "m-1.safetensors",
            "m-2.safetensors",
            INDEX,
            "tokenizer.model",
        ]
    );
    assert_eq!(
        fs::read(stand.folder().join("m-1.safetensors")).unwrap(),
        one
    );
    let deep = stand.folder().join("extra/tokens/vocab.txt");
    assert_eq!(fs::read(&deep).unwrap(), b"a b");
    // The server is another user than the fetch.
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode();
    for file in [&deep, &stand.folder().join(FETCH_DONE)] {
        assert_eq!(mode(file) & 0o044, 0o044, "{}", file.display());
    }
    for folder in [stand.folder(), stand.folder().join("extra/tokens")] {
        assert_eq!(mode(&folder) & 0o055, 0o055, "{}", folder.display());
    }

    // It is done: another try asks for nothing.
    stand.asked();
    stand.said.lock().unwrap().clear();
    stand.fetch().await.unwrap();
    assert!(stand.asked().is_empty());
    assert!(stand.log().contains("already"), "{}", stand.log());
}

/// Every pattern is a `*` and an ending, as [`is_fetched`] reads them.
#[test]
fn what_is_fetched_is_told_by_the_end_of_its_name() {
    for named in FETCHED_FILES {
        let end = named.strip_prefix('*').unwrap();
        assert!(!end.contains(['*', '?', '[']), "{named}");
    }
    assert!(is_fetched("a/b.json") && !is_fetched("b.json.py") && !is_fetched("json"));
}

#[tokio::test]
async fn what_was_told_wrong_is_refused_before_anything_is_touched() {
    let stand = Stand::of(9).await;
    let old = stand.volume.path().join(OTHER);
    fs::create_dir(&old).unwrap();
    let good = format!("hf://{NAME}:{COMMIT}");
    let root = stand.volume.path().display().to_string();
    let into = |folder: &str| format!("{root}/{folder}");
    let short = format!("hf://{NAME}:9c925d6");
    let whole = format!("hf://{NAME}");
    for (source, into, keep, kind, says) in [
        (
            &*good,
            into("lost+found"),
            vec![FOLDER],
            Kind::Arguments,
            "after --into",
        ),
        (
            &*good,
            into(&format!("../{FOLDER}")),
            vec![FOLDER],
            Kind::Arguments,
            "after --into",
        ),
        (
            &*good,
            into(&format!("{FOLDER}/")),
            vec![FOLDER],
            Kind::Arguments,
            "after --into",
        ),
        (
            &*good,
            format!("/elsewhere/{FOLDER}"),
            vec![FOLDER],
            Kind::Arguments,
            "after --into",
        ),
        (
            &*good,
            FOLDER.to_owned(),
            vec![FOLDER],
            Kind::Arguments,
            "after --into",
        ),
        (
            &*good,
            into(FOLDER),
            vec![],
            Kind::Arguments,
            "not told to keep",
        ),
        (
            &*good,
            into(FOLDER),
            vec!["abcdefabcdef"],
            Kind::Arguments,
            "not told to keep",
        ),
        (
            &*good,
            into(FOLDER),
            vec![FOLDER, "lost+found"],
            Kind::Arguments,
            "after --keep",
        ),
        (
            &*good,
            into("abcdefabcdef"),
            vec!["abcdefabcdef"],
            Kind::Arguments,
            "do not go into",
        ),
        (
            &*whole,
            into(FOLDER),
            vec![FOLDER],
            Kind::Source,
            "names no revision",
        ),
        (
            &*short,
            into(FOLDER),
            vec![FOLDER],
            Kind::Source,
            "write the full commit",
        ),
        (
            "s3://acme/tiny",
            into(FOLDER),
            vec![FOLDER],
            Kind::Source,
            "from Hugging Face alone",
        ),
        (
            "pvc://acme/tiny",
            into(FOLDER),
            vec![FOLDER],
            Kind::Source,
            "from Hugging Face alone",
        ),
        (
            "ftp://acme/tiny",
            into(FOLDER),
            vec![FOLDER],
            Kind::Source,
            "is not where a model is",
        ),
    ] {
        let failed = stand.told(source, &into, &keep).await.unwrap_err();
        assert_eq!(failed.kind, kind, "{failed:?}");
        assert!(failed.why.contains(says), "{failed:?}");
        assert_eq!(names(stand.volume.path()), [OTHER], "{failed:?}");
    }
    assert!(stand.asked().is_empty());
}

/// Only what Tenir fetched for a version that is gone leaves the volume.
#[tokio::test]
async fn the_files_of_versions_that_are_gone_make_room() {
    let stand = Stand::of(9).await;
    let volume = stand.volume.path();
    let elsewhere = tempfile::tempdir().unwrap();
    fs::write(elsewhere.path().join("kept"), "").unwrap();
    for folder in [
        OTHER,
        "aaaaaaaaaaaa",
        "lost+found",
        "0123456789ABC",
        "models/bbbbbbbbbbbb",
    ] {
        fs::create_dir_all(volume.join(folder).join("in")).unwrap();
        fs::write(volume.join(folder).join(FETCH_DONE), "").unwrap();
    }
    symlink(elsewhere.path(), volume.join(OTHER).join("link")).unwrap();
    symlink(elsewhere.path(), volume.join("cccccccccccc")).unwrap();
    fs::write(volume.join("dddddddddddd"), "a file").unwrap();
    let source = format!("hf://{NAME}:{COMMIT}");
    let into = stand.folder().display().to_string();
    let keep = ["aaaaaaaaaaaa", FOLDER];
    stand.told(&source, &into, &keep).await.unwrap();
    assert_eq!(
        names(volume),
        [
            "0123456789ABC",
            FOLDER,
            "aaaaaaaaaaaa",
            "cccccccccccc",
            "dddddddddddd",
            "lost+found",
            "models",
        ]
    );
    assert_eq!(names(&volume.join("models")), ["bbbbbbbbbbbb"]);
    assert_eq!(names(elsewhere.path()), ["kept"]);
}

/// A folder that cannot be removed whole no longer says that it is.
#[tokio::test]
async fn a_folder_half_removed_is_not_done() {
    let stand = Stand::of(9).await;
    let old = stand.volume.path().join(OTHER);
    let shut = old.join("shut");
    fs::create_dir_all(&shut).unwrap();
    fs::write(shut.join("a.json"), "").unwrap();
    fs::write(old.join(FETCH_DONE), "").unwrap();
    fs::set_permissions(&shut, fs::Permissions::from_mode(0o555)).unwrap();
    let fetched = stand.fetch().await;
    fs::set_permissions(&shut, fs::Permissions::from_mode(0o755)).unwrap();
    fetched.unwrap();
    assert!(old.exists() && !old.join(FETCH_DONE).exists());
    let says = format!("could not remove all the files of {OTHER}");
    assert!(stand.log().contains(&says), "{}", stand.log());
}

/// A connection that is cut costs what was not written, in the same try.
#[tokio::test]
async fn a_file_that_is_cut_goes_on_where_it_was() {
    let stand = Stand::of(3 * MIB).await;
    stand.does(WEIGHTS, [Deed::Cut(2 * MIB), Deed::Cut(10)]);
    stand.fetch().await.unwrap();
    let from = [0, 2 * MIB as u64, 2 * MIB as u64 + 10];
    assert_eq!(stand.asked_for(WEIGHTS), from);
    let got = fs::read(stand.folder().join(WEIGHTS)).unwrap();
    assert_eq!(got, content(3 * MIB));
}

/// What a try that was stopped leaves is no whole file, and the next one goes
/// on with it. The files that were whole stay.
#[tokio::test]
async fn a_try_that_is_stopped_is_gone_on_with() {
    let stand = Stand::of(3 * MIB).await;
    stand.does(WEIGHTS, [Deed::Stall(5 * MIB / 2)]);
    {
        let fetch = stand.fetch();
        tokio::pin!(fetch);
        let part = async {
            while Progress::read(&stand.log()).is_none_or(|p| p.there < MIB as u64) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::select! {
            ended = &mut fetch => panic!("it ended: {ended:?}"),
            () = part => {}
            () = tokio::time::sleep(Duration::from_secs(20)) => panic!("{}", stand.log()),
        }
    }
    assert!(!stand.holds().contains(&WEIGHTS.to_owned()));
    assert!(!stand.holds().contains(&FETCH_DONE.to_owned()));
    let first = stand.asked();
    assert!(first.contains(&("config.json".into(), 0)), "{first:?}");
    // As a stricter mask of the first try would have left them.
    let parts = stand.folder().join(".tenir-parts");
    let [part]: [String; 1] = names(&parts).try_into().unwrap();
    let mode = |path: &Path, mode| fs::set_permissions(path, fs::Permissions::from_mode(mode));
    mode(&parts.join(part), 0o600).unwrap();
    mode(&stand.folder(), 0o700).unwrap();

    stand.fetch().await.unwrap();
    let again = stand.asked();
    let [(list, 0), (weights, from)] = again.as_slice() else {
        panic!("{again:?}");
    };
    assert_eq!((list.as_str(), weights.as_str()), ("list", WEIGHTS));
    assert!((MIB as u64..3 * MIB as u64).contains(from), "{from}");
    let got = fs::read(stand.folder().join(WEIGHTS)).unwrap();
    assert_eq!(got, content(3 * MIB));
    assert!(!parts.exists());
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode();
    assert_eq!(mode(&stand.folder()) & 0o055, 0o055);
    assert_eq!(mode(&stand.folder().join(WEIGHTS)) & 0o044, 0o044);
}

/// A part of the full size is no whole file: its hash is taken first.
#[tokio::test]
async fn what_is_wrong_in_a_part_is_fetched_again() {
    let stand = Stand::of(3 * MIB).await;
    stand.does(WEIGHTS, [Deed::Cut(2 * MIB)]);
    stand.does(WEIGHTS, (0..20).map(|_| Deed::Cut(0)));
    assert_eq!(stand.fails().await, Kind::NoAnswer);
    let parts = stand.folder().join(".tenir-parts");
    let [part]: [String; 1] = names(&parts).try_into().unwrap();
    // As a crash can leave it: the length is there, and the content is not.
    fs::write(parts.join(part), vec![0; 3 * MIB]).unwrap();
    stand.state.lock().unwrap().deeds.clear();
    stand.asked();
    stand.fetch().await.unwrap();
    assert_eq!(stand.asked_for(WEIGHTS), [0]);
    let got = fs::read(stand.folder().join(WEIGHTS)).unwrap();
    assert_eq!(got, content(3 * MIB));
}

#[tokio::test]
async fn a_file_that_does_not_match_is_fetched_once_more() {
    for file in [WEIGHTS, "config.json"] {
        let stand = Stand::of(2 * MIB).await;
        stand.does(file, [Deed::Wrong]);
        stand.fetch().await.unwrap();
        assert_eq!(stand.asked_for(file), [0, 0]);

        let stand = Stand::of(2 * MIB).await;
        stand.does(file, [Deed::Wrong, Deed::Wrong]);
        let failed = stand.fetch().await.unwrap_err();
        assert_eq!(failed.kind, Kind::Mismatch);
        assert!(failed.why.contains(file), "{failed:?}");
        assert_eq!(stand.asked_for(file), [0, 0]);
        let holds = stand.holds();
        assert!(!holds.contains(&file.to_owned()) && !holds.contains(&FETCH_DONE.to_owned()));
    }
    // One of another size than the list says is read no further.
    let stand = Stand::of(2 * MIB).await;
    let longer = content(2 * MIB + 1);
    stand
        .state
        .lock()
        .unwrap()
        .files
        .insert(WEIGHTS.into(), longer);
    assert_eq!(stand.fails().await, Kind::Mismatch);
}

/// No name of the hub's leads out of the folder, and no link that is there.
#[tokio::test]
async fn nothing_is_written_outside_the_folder() {
    for name in [
        "../out.json",
        "/out.json",
        "a/../../out.json",
        "a//b.json",
        ".tenir-parts/a.json",
    ] {
        let stand = Stand::with(&[(WEIGHTS, b"w"), (name, b"out")]).await;
        let failed = stand.fetch().await.unwrap_err();
        assert_eq!(failed.kind, Kind::Unusable, "{name}");
        assert!(failed.why.contains(name), "{failed:?}");
        assert!(names(stand.volume.path()).is_empty(), "{name}");
    }

    let elsewhere = tempfile::tempdir().unwrap();
    let there = elsewhere.path().join("vocab.txt");
    fs::write(&there, "x y").unwrap();
    let stand = Stand::with(&[
        (WEIGHTS, b"w"),
        ("tokens/vocab.txt", b"a b"),
        ("a.json", b"{}"),
    ])
    .await;
    // The folder itself.
    symlink(elsewhere.path(), stand.folder()).unwrap();
    assert_eq!(stand.fails().await, Kind::InTheWay);
    fs::remove_file(stand.folder()).unwrap();
    // A folder in it, which holds a file of the right name and size.
    fs::create_dir(stand.folder()).unwrap();
    symlink(elsewhere.path(), stand.folder().join("tokens")).unwrap();
    assert_eq!(stand.fails().await, Kind::InTheWay);
    fs::remove_file(stand.folder().join("tokens")).unwrap();
    // And a file.
    let _ = fs::remove_file(stand.folder().join("a.json"));
    symlink(&there, stand.folder().join("a.json")).unwrap();
    stand.fetch().await.unwrap();
    let file = stand.folder().join("a.json");
    assert!(fs::symlink_metadata(&file).unwrap().is_file());
    assert_eq!(fs::read(&file).unwrap(), b"{}");
    assert_eq!(fs::read(&there).unwrap(), b"x y");
    assert_eq!(names(elsewhere.path()), ["vocab.txt"]);
}

#[tokio::test]
async fn the_log_says_how_far_it_is() {
    let stand = Stand::of(3 * MIB).await;
    stand.does(
        WEIGHTS,
        [Deed::Cut(2 * MIB), Deed::Says(503, "retry-after: 1")],
    );
    stand.fetch().await.unwrap();
    let progress: Vec<Progress> = stand.log().lines().filter_map(Progress::read).collect();
    let total = 3 * MIB as u64 + 2;
    assert!(progress.iter().all(|p| p.total == total), "{progress:?}");
    assert!(
        progress.is_sorted_by(|a, b| a.there < b.there),
        "{progress:?}"
    );
    // It is said while the fetch waits.
    let waits = progress.iter().any(|p| p.there == 2 * MIB as u64 + 2);
    assert!(waits, "{progress:?}");
}

#[tokio::test]
async fn why_the_hub_gives_nothing_is_told_apart() {
    for (at, deed, kind, says) in [
        (
            "list",
            Deed::Says(404, "x-error-code: RevisionNotFound"),
            Kind::Gone,
            "no commit",
        ),
        (
            "list",
            Deed::Says(404, "x-error-code: RepoNotFound"),
            Kind::Gone,
            "shows Tenir no model",
        ),
        (
            "list",
            Deed::Says(401, "x-error-message: Invalid credentials in"),
            Kind::TokenRefused,
            "does not accept the token",
        ),
        (
            WEIGHTS,
            Deed::Says(403, "x-error-code: GatedRepo"),
            Kind::NoAccess,
            "the account of Tenir's Hugging Face token is not one of them",
        ),
        // Longer than the Job may take, so it is said at once.
        (
            WEIGHTS,
            Deed::Says(429, "retry-after: 90000"),
            Kind::SlowDown,
            "asks Tenir to slow down",
        ),
        (
            "list",
            Deed::Says(429, "ratelimit: \"api\";r=0;t=90000"),
            Kind::SlowDown,
            "asks Tenir to slow down",
        ),
    ] {
        let stand = Stand::of(9).await;
        stand.does(at, [deed]);
        let failed = stand.fetch().await.unwrap_err();
        assert_eq!(failed.kind, kind, "{failed:?}");
        assert!(failed.why.contains(says), "{failed:?}");
        assert_eq!(stand.asked_for(at), [0]);
    }
    let stand = Stand::of(9).await;
    stand.does("list", (0..20).map(|_| Deed::Says(503, "x-a: b")));
    let failed = stand.fetch().await.unwrap_err();
    assert_eq!(failed.kind, Kind::NoAnswer);
    assert!(failed.why.contains("(the hub answered 503)"), "{failed:?}");
    assert_eq!(stand.asked_for("list").len(), 20);
}

/// The hub says how long to wait, and is asked again no sooner.
#[tokio::test]
async fn it_waits_as_long_as_the_hub_asks_for() {
    for header in ["retry-after: 1", "ratelimit: \"resolvers\";r=0;t=1"] {
        let stand = Stand::of(9).await;
        stand.does(WEIGHTS, [Deed::Says(429, header)]);
        let start = Instant::now();
        stand.fetch().await.unwrap();
        assert!(start.elapsed() >= Duration::from_secs(1), "{header}");
        assert_eq!(stand.asked_for(WEIGHTS), [0, 0]);
    }
}

#[tokio::test]
async fn a_volume_without_room_is_said_before_anything_is_fetched() {
    let stand = Stand::of(9).await;
    let list = stand.state.lock().unwrap().list.clone();
    let huge = list.replace("\"size\":9", "\"size\":4000000000000000000");
    assert_ne!(huge, list);
    stand.state.lock().unwrap().list = huge;
    assert_eq!(stand.fails().await, Kind::VolumeFull);
    assert_eq!(stand.asked(), [("list".to_owned(), 0)]);
    assert_eq!(
        full(Some(1_290_000_000), 28_910_000_000, 29_440_000_000).why,
        "the volume of the model's files has 1.2 GB left and is too small: 29.0 GB of the model's 29.5 GB are still to come; ask ops for more room on it, or choose a smaller version of the model"
    );
}

#[tokio::test]
async fn a_volume_that_may_not_be_written_to_is_said() {
    let stand = Stand::of(9).await;
    let mode = |mode| fs::set_permissions(stand.volume.path(), fs::Permissions::from_mode(mode));
    mode(0o555).unwrap();
    let failed = stand.fetch().await;
    mode(0o755).unwrap();
    let failed = failed.unwrap_err();
    assert_eq!(failed.kind, Kind::VolumeClosed);
    assert_eq!(
        failed.why,
        format!(
            "the fetch runs as user and group 10001, which may not write to `{FOLDER}` of the volume of the model's files: ask ops to give that user or that group the right to write to the volume"
        )
    );
    let broke = |kind: ErrorKind| Broke {
        path: "/v/x".into(),
        error: kind.into(),
    };
    let kind = |of| failed_on_volume(Path::new("/v"), &broke(of)).kind;
    assert_eq!(kind(ErrorKind::ReadOnlyFilesystem), Kind::VolumeClosed);
    assert_eq!(kind(ErrorKind::StaleNetworkFileHandle), Kind::Volume);
    assert!(is_full(&broke(ErrorKind::StorageFull)));
    assert!(is_full(&broke(ErrorKind::QuotaExceeded)));
}

/// The fetch has no token, or one that is none.
#[tokio::test]
async fn a_token_that_is_missing_or_none_is_said() {
    let stand = Stand::of(9).await;
    stand.does(WEIGHTS, [Deed::Says(401, "x-error-code: GatedRepo")]);
    let source = format!("hf://{NAME}:{COMMIT}");
    let into = stand.folder().display().to_string();
    let with = |token| {
        let asked = Asked {
            source: &source,
            into: &into,
            keep: &[],
            volume: stand.volume.path(),
            token,
        };
        let keep = vec![FOLDER.to_owned()];
        let address = stand.address.clone();
        async move {
            let asked = Asked {
                keep: &keep,
                ..asked
            };
            fetch_from(asked, |hub| hub.at(&address), SAY_EVERY, |_| {})
                .await
                .unwrap_err()
        }
    };
    let missing = with(None).await;
    assert_eq!(missing.kind, Kind::TokenMissing);
    assert!(
        missing.why.contains("checkpoints.readSecret"),
        "{missing:?}"
    );
    let broken = with(Some("two\nlines")).await;
    assert_eq!(broken.kind, Kind::TokenRefused);
    assert!(!broken.why.contains("lines"), "{broken:?}");
}
