// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir service-proof` as its Job runs it, against a small server that
//! answers each path in its own way: well, late, never, cut short, or with a
//! lie about its length.

use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tenir_keeper::service_proof::{Kind, ScenarioSeen, Seen, read};

/// Words that every answer's body holds, and no line may.
const BODY: &str = "what-the-service-said";

/// How long an answer may take here. Long enough for a busy machine to answer
/// in time, and what is late is late by less than the check waits.
const WITHIN: u64 = 1_000;

/// The service, and every request it got: the number of its connection, and
/// its text.
struct Shop {
    url: String,
    asked: Arc<Mutex<Vec<(usize, String)>>>,
}

impl Shop {
    fn open() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let shop = Self {
            url,
            asked: asked.clone(),
        };
        std::thread::spawn(move || {
            for (number, connection) in listener.incoming().enumerate() {
                let (Ok(connection), asked) = (connection, asked.clone()) else {
                    return;
                };
                std::thread::spawn(move || {
                    let _ = serve(connection, number, &asked);
                });
            }
        });
        shop
    }

    /// The paths asked, in order.
    fn paths(&self) -> Vec<String> {
        let asked = self.asked.lock().unwrap();
        asked
            .iter()
            .map(|(_, request)| request.split(' ').nth(1).unwrap_or_default().to_owned())
            .collect()
    }
}

/// Answers every request of one connection, as a server that keeps it open.
fn serve(
    mut connection: TcpStream,
    number: usize,
    asked: &Mutex<Vec<(usize, String)>>,
) -> std::io::Result<()> {
    loop {
        let Some(request) = request(&mut connection)? else {
            return Ok(());
        };
        let path = request.split(' ').nth(1).unwrap_or_default().to_owned();
        asked.lock().unwrap().push((number, request));
        let whole = |status: &str, body: &str| {
            format!(
                "HTTP/1.1 {status}\r\ncontent-length: {}\r\n\r\n{body}",
                body.len()
            )
        };
        match path.as_str() {
            "/late" => {
                std::thread::sleep(Duration::from_millis(WITHIN + 150));
                connection.write_all(whole("200 OK", BODY).as_bytes())?;
            }
            // It begins in time, and its end never comes.
            "/unfinished" => {
                let start = format!("HTTP/1.1 200 OK\r\ncontent-length: 1000\r\n\r\n{BODY}");
                connection.write_all(start.as_bytes())?;
                std::thread::sleep(Duration::from_secs(60));
            }
            "/silent" => std::thread::sleep(Duration::from_secs(60)),
            "/hangs-up" => return Ok(()),
            // It answers in good time, while the check itself is held up.
            "/held" => {
                std::thread::sleep(Duration::from_millis(600));
                connection.write_all(whole("200 OK", BODY).as_bytes())?;
            }
            "/no-http" => {
                return connection.write_all(format!("220 {BODY} ESMTP\r\n\r\n").as_bytes());
            }
            "/bad-header" => {
                let start = format!("HTTP/1.1 200 OK\r\nbad header: {BODY}\r\n\r\n");
                return connection.write_all(start.as_bytes());
            }
            "/bad-parts" => {
                let start = "HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n";
                return connection.write_all(format!("{start}{BODY}\r\n").as_bytes());
            }
            "/half" => {
                let start = format!("HTTP/1.1 200 OK\r\ncontent-length: 1000\r\n\r\n{BODY}");
                return connection.write_all(start.as_bytes());
            }
            // It says that its answer is shorter than it is.
            "/lies" => {
                let start = format!("HTTP/1.1 200 OK\r\ncontent-length: 4\r\n\r\npaid {BODY}");
                return connection.write_all(start.as_bytes());
            }
            "/broken" => connection.write_all(whole("503 Service Unavailable", BODY).as_bytes())?,
            "/moved" => connection
                .write_all(b"HTTP/1.1 302 Found\r\nlocation: /fast\r\ncontent-length: 0\r\n\r\n")?,
            "/large" => {
                let body = format!("first {}last", format!("{BODY} ").repeat(500_000));
                connection.write_all(whole("200 OK", &body).as_bytes())?;
            }
            _ => connection.write_all(whole("200 OK", &format!("{BODY}\npaid")).as_bytes())?,
        }
    }
}

/// The next request with its body, or none at the connection's end.
fn request(connection: &mut TcpStream) -> std::io::Result<Option<String>> {
    let mut text = Vec::new();
    let mut byte = [0];
    while !text.ends_with(b"\r\n\r\n") {
        if connection.read(&mut byte)? == 0 {
            return Ok(None);
        }
        text.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&text).to_ascii_lowercase();
    let length = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .map_or(0, |length| length.trim().parse().unwrap());
    let mut body = vec![0; length];
    connection.read_exact(&mut body)?;
    text.extend(body);
    Ok(Some(String::from_utf8_lossy(&text).into_owned()))
}

fn get(name: &str, path: &str) -> Value {
    json!({ "name": name, "method": "GET", "path": path, "status": 200 })
}

fn plan(pass: (u32, u32), scenarios: Vec<Value>) -> Value {
    json!({
        "answerWithinMs": WITHIN, "mustPass": pass.0, "rounds": pass.1, "scenarios": scenarios,
    })
}

fn command(url: &str, plan: &std::path::Path, more: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tenir"));
    command
        .args(["service-proof", "--url", url, "--plan"])
        .arg(plan)
        .args(more)
        // A proxy that the environment names is never asked.
        .env("http_proxy", "http://127.0.0.1:9")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

/// What the check saw, from its last line, and the status it ended with.
fn said(out: &Output) -> (Seen, i32) {
    let log = String::from_utf8(out.stdout.clone()).unwrap();
    let errors = String::from_utf8_lossy(&out.stderr);
    assert!(errors.is_empty(), "{errors}");
    assert!(!log.contains(BODY), "{log}");
    let seen = read(log.lines().last().unwrap_or_default()).unwrap_or_else(|| panic!("{log}"));
    (seen, out.status.code().expect("a status"))
}

fn checked(url: &str, plan: &Value, more: &[&str]) -> (Seen, i32) {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("plan.json");
    std::fs::write(&file, plan.to_string()).unwrap();
    said(&command(url, &file, more).output().unwrap())
}

/// The one failure of `scenario`, which failed its one round.
fn failure<'a>(seen: &'a Seen, scenario: &str) -> (Kind, &'a str) {
    let one = named(seen, scenario);
    assert_eq!((one.rounds.as_str(), one.why.len()), ("f", 1), "{one:?}");
    (one.why[0].kind, &one.why[0].why)
}

fn named<'a>(seen: &'a Seen, scenario: &str) -> &'a ScenarioSeen {
    let mut all = seen.scenarios.iter();
    all.find(|s| s.name == scenario).unwrap()
}

#[test]
fn each_way_to_answer_has_its_own_word() {
    let shop = Shop::open();
    let mut wants = get("wants-more", "/fast");
    wants["pattern"] = json!("^refunded$");
    let mut deep = get("deep", "/large");
    deep["pattern"] = json!("last$");
    let mut large = get("large", "/large");
    large["pattern"] = json!("^first");
    let mut lies = get("lies", "/lies");
    lies["pattern"] = json!("^paid$");
    let plan = plan(
        (1, 1),
        vec![
            get("fast", "/fast"),
            get("late", "/late"),
            get("unfinished", "/unfinished"),
            get("silent", "/silent"),
            get("hangs-up", "/hangs-up"),
            get("half", "/half"),
            get("no-http", "/no-http"),
            get("bad-header", "/bad-header"),
            get("bad-parts", "/bad-parts"),
            get("broken", "/broken"),
            get("moved", "/moved"),
            wants,
            deep,
            large,
            lies,
        ],
    );
    let (seen, status) = checked(&shop.url, &plan, &["--rounds", "1"]);
    assert_eq!(status, 1, "{seen:?}");
    // What the server says of its length is what a caller reads.
    for passes in ["fast", "large", "lies"] {
        let one = named(&seen, passes);
        assert_eq!((one.rounds.as_str(), one.why.len()), ("p", 0), "{one:?}");
        assert!(one.longest_ms.is_some_and(|ms| ms <= WITHIN), "{one:?}");
    }
    let (kind, why) = failure(&seen, "late");
    assert_eq!(kind, Kind::Late);
    assert!(why.contains("over 1s"), "{why}");
    assert_eq!(
        failure(&seen, "unfinished"),
        (
            Kind::Late,
            "GET `/unfinished` took over 1s for its whole answer"
        )
    );
    assert_eq!(named(&seen, "unfinished").longest_ms, None);
    assert_eq!(
        failure(&seen, "silent"),
        (
            Kind::Silent,
            "GET `/silent` got no answer, and waited over 1s"
        )
    );
    assert_eq!(
        failure(&seen, "hangs-up"),
        (
            Kind::Silent,
            "GET `/hangs-up` got no answer: the service closed the connection"
        )
    );
    assert_eq!(
        failure(&seen, "half"),
        (
            Kind::Body,
            "GET `/half` answered 200 and broke off before the end of its answer"
        )
    );
    for (name, why) in [
        ("no-http", "invalid HTTP version parsed"),
        ("bad-header", "invalid HTTP header parsed"),
        ("bad-parts", "the parts of its body have no valid lengths"),
    ] {
        let said = format!("GET `/{name}` got something that is no HTTP answer: {why}");
        assert_eq!(failure(&seen, name), (Kind::Body, said.as_str()));
    }
    assert_eq!(
        failure(&seen, "broken"),
        (
            Kind::Status,
            "GET `/broken` answered 503, and the scenario wants 200"
        )
    );
    assert_eq!(
        failure(&seen, "moved"),
        (
            Kind::Status,
            "GET `/moved` answered 302, and the scenario wants 200"
        )
    );
    assert_eq!(
        failure(&seen, "wants-more"),
        (
            Kind::Body,
            "GET `/fast` answered 200, and its body does not match `^refunded$`"
        )
    );
    assert_eq!(
        failure(&seen, "deep"),
        (
            Kind::Body,
            "GET `/large` answered 200, and the first 64 KiB of its body does not match `last$`"
        )
    );
    // Each once, whatever came of it.
    assert_eq!(shop.paths().len(), 15, "{:?}", shop.paths());
}

#[test]
fn a_refused_connection_is_a_failure() {
    // A port that was free a moment ago, and that nothing listens on.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let (seen, status) = checked(
        &url,
        &plan((1, 1), vec![get("fast", "/fast")]),
        &["--rounds", "1"],
    );
    assert_eq!(status, 1, "{seen:?}");
    assert_eq!(
        failure(&seen, "fast"),
        (
            Kind::Refused,
            "GET `/fast` was refused: nothing took the connection"
        )
    );
}

/// Round after round, each request on a connection of its own, and none for a
/// scenario that can no longer pass.
#[test]
fn a_scenario_that_is_lost_is_not_sent_again() {
    let shop = Shop::open();
    let plan = plan((4, 5), vec![get("broken", "/broken"), get("fast", "/fast")]);
    let (seen, status) = checked(&shop.url, &plan, &["--rounds", "5"]);
    assert_eq!(status, 1);
    assert_eq!((seen.rounds, seen.must_pass), (5, 4));
    assert_eq!(named(&seen, "broken").rounds, "ff");
    assert_eq!(named(&seen, "fast").rounds, "ppppp");
    assert_eq!(
        shop.paths(),
        [
            "/broken", "/fast", "/broken", "/fast", "/fast", "/fast", "/fast"
        ]
    );
    let asked = shop.asked.lock().unwrap();
    let connections: std::collections::BTreeSet<usize> = asked.iter().map(|(n, _)| *n).collect();
    assert_eq!(connections.len(), asked.len());
}

#[test]
fn a_round_of_the_schedule_leaves_out_what_is_for_proofs() {
    let shop = Shop::open();
    let mut pay = json!({
        "name": "pay", "method": "POST", "path": "/pay", "status": 200, "pattern": "^paid$",
        "contentType": "application/json", "body": "{\"order\":\"test-0001\"}",
    });
    pay["proofOnly"] = json!(true);
    let both = plan((4, 5), vec![get("fast", "/fast"), pay.clone()]);
    let (seen, status) = checked(&shop.url, &both, &["--rounds", "1", "--cadence"]);
    assert_eq!(
        (status, seen.must_pass, seen.scenarios.len()),
        (0, 1, 1),
        "{seen:?}"
    );
    assert_eq!(shop.paths(), ["/fast"]);

    let (seen, status) = checked(&shop.url, &both, &["--rounds", "1"]);
    assert_eq!((status, seen.scenarios.len()), (0, 2), "{seen:?}");
    let (_, paid) = shop.asked.lock().unwrap().last().unwrap().clone();
    assert!(paid.starts_with("POST /pay HTTP/1.1\r\n"), "{paid}");
    assert!(
        paid.contains("content-type: application/json\r\n"),
        "{paid}"
    );
    assert!(
        paid.ends_with("\r\n\r\n{\"order\":\"test-0001\"}"),
        "{paid}"
    );
    for ours in ["authorization", "user-agent", "tenir"] {
        assert!(!paid.to_ascii_lowercase().contains(ours), "{paid}");
    }

    // With nothing for the schedule, it says nothing of the service.
    let (seen, status) = checked(
        &shop.url,
        &plan((1, 1), vec![pay]),
        &["--rounds", "1", "--cadence"],
    );
    assert_eq!((status, seen.scenarios.len()), (2, 0));
}

#[test]
fn a_check_that_cannot_try_says_nothing_of_the_service() {
    let shop = Shop::open();
    let (seen, status) = checked(&shop.url, &json!({ "rounds": 5 }), &["--rounds", "5"]);
    assert_eq!(status, 2);
    assert!(seen.error.unwrap().contains("is not one: missing field"));
    let gone = command(
        &shop.url,
        std::path::Path::new("nowhere/plan.json"),
        &["--rounds", "1"],
    );
    let (seen, status) = said(&{ gone }.output().unwrap());
    assert_eq!(status, 2);
    assert!(
        seen.error
            .unwrap()
            .starts_with("the plan nowhere/plan.json could not be read")
    );
    assert!(shop.paths().is_empty());
}

/// Starts a check, and gives it once the service was asked for `path`.
fn asked_for(shop: &Shop, plan: &Value, rounds: &str, path: &str) -> std::process::Child {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("plan.json");
    std::fs::write(&file, plan.to_string()).unwrap();
    let child = command(&shop.url, &file, &["--rounds", rounds])
        .spawn()
        .unwrap();
    let began = std::time::Instant::now();
    while !shop.paths().iter().any(|asked| asked == path) {
        assert!(began.elapsed() < Duration::from_secs(60), "no request");
        std::thread::sleep(Duration::from_millis(5));
    }
    child
}

fn send(signal: &str, child: &std::process::Child) {
    let id = child.id().to_string();
    let kill = Command::new("kill").args([signal, &id]).status().unwrap();
    assert!(kill.success());
}

/// Kubernetes sends SIGTERM when a node is drained or the Job's deadline is
/// over. What is certain by then is said, and the rest told nothing.
#[test]
fn a_check_that_is_told_to_stop_says_what_it_knows() {
    let slow = |pass, scenarios| {
        let mut plan = plan(pass, scenarios);
        plan["answerWithinMs"] = json!(60_000);
        plan
    };
    let shop = Shop::open();
    let nothing_yet = slow((1, 1), vec![get("silent", "/silent")]);
    let child = asked_for(&shop, &nothing_yet, "1", "/silent");
    send("-TERM", &child);
    let (seen, status) = said(&child.wait_with_output().unwrap());
    assert_eq!((status, seen.error.clone()), (2, None), "{seen:?}");
    let silent = named(&seen, "silent");
    assert_eq!(silent.rounds, "n");
    assert_eq!(
        silent.untold.as_deref(),
        Some("the check was stopped before its answer")
    );

    // One had failed for good, whatever the others would have come to.
    let shop = Shop::open();
    let scenarios = vec![
        get("broken", "/broken"),
        get("fast", "/fast"),
        get("silent", "/silent"),
    ];
    let child = asked_for(&shop, &slow((3, 3), scenarios), "3", "/silent");
    send("-TERM", &child);
    let (seen, status) = said(&child.wait_with_output().unwrap());
    assert_eq!(status, 1, "{seen:?}");
    let rounds = ["broken", "fast", "silent"].map(|name| named(&seen, name).rounds.as_str());
    assert_eq!(rounds, ["f", "pnn", "nnn"]);
}

/// The answer was there in time. Only the check did not run to see it, as on
/// a node that is too busy.
#[test]
fn a_check_that_was_held_up_does_not_blame_the_service() {
    let shop = Shop::open();
    let child = asked_for(
        &shop,
        &plan((1, 1), vec![get("held", "/held")]),
        "1",
        "/held",
    );
    send("-STOP", &child);
    std::thread::sleep(Duration::from_millis(WITHIN + 700));
    send("-CONT", &child);
    let (seen, status) = said(&child.wait_with_output().unwrap());
    assert_eq!(status, 2, "{seen:?}");
    let held = named(&seen, "held");
    assert_eq!((held.rounds.as_str(), held.longest_ms), ("n", None));
    let why = held.untold.as_deref().unwrap();
    assert!(
        why.starts_with("the check itself was held up for "),
        "{why}"
    );
}
