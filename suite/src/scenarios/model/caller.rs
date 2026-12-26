// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A pod that calls the door in front of models as one service account, and
//! what its answers were.

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use serde_json::{Value, json};
use tenir_packs::render::model_door;

use super::watch::Trace;
use super::{APPLY, minutes};
use crate::cluster::{Cluster, wait_until};

/// What the callers' pods run: curl's own image.
const CURL: &str = "quay.io/curl/curl:8.24.0@sha256:7e4453d5b75226300a567e6b7b865d8c0da503d1550bbf5cd57849d69c8d9d4c";

/// How many pieces a question asks for, each one token of the model.
const PIECES: usize = 64;

/// The ConfigMap of the callers' own copy of the door's certificate. The
/// product's is called otherwise, so that one that is missing shows.
const DOOR_CA: &str = "suite-door-ca";
/// How far apart the server gives its pieces, in seconds
/// (`suite/cluster/models-engine/vllm`).
const APART: f64 = 0.02;
/// How many times a caller asks for an answer that has to come piece by piece.
const TRIES: usize = 3;

/// Asks `$1` with the header `$2` and the body `$3`, with the pod's own token,
/// which stays in the pod. It stamps every line of the answer as it comes with
/// the node's uptime, which the shell reads by itself, in hundredths of a
/// second. It prints curl's exit code, the status, curl's two times and the
/// uptime when it asked; then what curl complained of, after `!`; then the
/// answer's lines, each after its stamp.
const ASK: &str = r#"d=$(mktemp -d)
read -r asked _ < /proc/uptime
{
  curl --silent --show-error --no-buffer --max-time 60 --cacert /run/door/ca.crt \
    -w "%output{$d/said}%{http_code} %{time_starttransfer} %{time_total}" \
    -H "Authorization: Bearer $(cat /run/door/token)" -H 'Content-Type: application/json' \
    -H "$2" --data-binary "$3" "$1" 2> "$d/error"
  echo "$?" > "$d/code"
} | while IFS= read -r line || [ -n "$line" ]; do
  read -r now _ < /proc/uptime
  printf '%s %s\n' "$now" "$line"
done > "$d/lines"
echo "$(cat "$d/code") $(cat "$d/said") $asked"
sed 's/^/! /' "$d/error"
cat "$d/lines"
rm -rf "$d"
"#;

/// What stands after each answer of [`Caller::keeps_asking`].
const NEXT: &str = "@@";
/// How many tokens each of those answers has, as the classes of the traffic
/// say, and how long the caller waits before it asks again.
const SHORT: usize = 20;
const BETWEEN: &str = "0.5";

/// The times of one answer that came to its end, as the caller has them, in
/// seconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Times {
    /// From the question to the first token.
    pub first: f64,
    /// From one token to the next, on average.
    pub each: f64,
    /// When it was asked and when its last line came, by the node's clock.
    pub asked: f64,
    pub ended: f64,
}

/// What the door said to one caller.
#[derive(Debug, Default)]
struct Tally {
    /// How many times a model answered at each address, and when last.
    answered: BTreeMap<String, (u64, jiff::Timestamp)>,
    refused: u64,
}

/// A pod that calls the door as one service account.
pub struct Caller<'a> {
    cluster: &'a Cluster,
    trace: &'a Trace,
    pub namespace: String,
    /// The pod's name.
    pub name: String,
    /// The times of every answer that came to its end, by the class.
    answers: Mutex<BTreeMap<String, Vec<Times>>>,
    tally: Mutex<Tally>,
}

impl<'a> Caller<'a> {
    /// A pod of this name that runs as this service account, with its token
    /// for the door and the certificate of the door's authority.
    pub fn start(
        cluster: &'a Cluster,
        trace: &'a Trace,
        namespace: &str,
        runs_as: &str,
        name: &str,
        authority: &str,
    ) -> anyhow::Result<Self> {
        let authority = json!({
            "apiVersion": "v1",
            "kind": "ConfigMap",
            "metadata": { "name": DOOR_CA, "namespace": namespace },
            "data": { "ca.crt": authority },
        });
        let mut pod = pod_with_curl(namespace, runs_as, name);
        let spec = &mut pod["spec"];
        spec["containers"][0]["volumeMounts"] =
            json!([{ "name": "door", "mountPath": "/run/door", "readOnly": true }]);
        spec["volumes"] = json!([{ "name": "door", "projected": { "sources": [
            { "serviceAccountToken": {
                "audience": model_door::AUDIENCE, "expirationSeconds": 3600, "path": "token",
            } },
            { "configMap": { "name": DOOR_CA } },
        ] } }]);
        Self::run(cluster, trace, namespace, name, &[authority, pod])
    }

    /// A pod of this name with nothing but curl, to try addresses from
    /// ([`Caller::reach`]).
    pub fn with_curl_alone(
        cluster: &'a Cluster,
        trace: &'a Trace,
        namespace: &str,
        name: &str,
    ) -> anyhow::Result<Self> {
        let pod = pod_with_curl(namespace, "default", name);
        Self::run(cluster, trace, namespace, name, &[pod])
    }

    fn run(
        cluster: &'a Cluster,
        trace: &'a Trace,
        namespace: &str,
        name: &str,
        objects: &[Value],
    ) -> anyhow::Result<Self> {
        let list = json!({ "apiVersion": "v1", "kind": "List", "items": objects });
        cluster.kubectl_with(&APPLY, Some(list.to_string().as_bytes()))?;
        cluster.kubectl(&[
            "-n",
            namespace,
            "wait",
            "--for=condition=Ready",
            &format!("pod/{name}"),
            "--timeout=3m",
        ])?;
        Ok(Self {
            cluster,
            trace,
            namespace: namespace.to_owned(),
            name: name.to_owned(),
            answers: Mutex::default(),
            tally: Mutex::default(),
        })
    }

    /// What a script prints that the pod's shell runs, stopped after 90 s.
    pub(super) fn sh(&self, script: &str, arguments: &[&str]) -> anyhow::Result<String> {
        let mut args = vec![
            "-n",
            &self.namespace,
            "exec",
            &self.name,
            "--",
            "sh",
            "-c",
            script,
            "caller",
        ];
        args.extend(arguments);
        self.cluster.kubectl_within(&args, Duration::from_secs(90))
    }

    /// Asks for a streamed chat completion of [`PIECES`] pieces at `address`,
    /// such as `support/assistant`, in a class. An answer that was cut, or
    /// none at all, comes back too, with curl's word for it.
    pub fn ask(&self, address: &str, model: &str, class: &str) -> anyhow::Result<Answer> {
        let out = self.runs(ASK, address, model, class, PIECES)?;
        let answer = Answer::of(&out);
        self.had(address, class, &answer, PIECES);
        Ok(answer)
    }

    /// Asks `times` times for a short streamed answer, one after the other and
    /// half a second apart, all in one run of the pod's shell. Each has to come
    /// to its end.
    pub fn keeps_asking(
        &self,
        address: &str,
        model: &str,
        class: &str,
        times: usize,
    ) -> anyhow::Result<()> {
        let script = format!(
            "n=0\nwhile [ \"$n\" -lt {times} ]; do\n{ASK}echo '{NEXT}'\nn=$((n + 1))\nsleep {BETWEEN}\ndone\n"
        );
        let out = self.runs(&script, address, model, class, SHORT)?;
        let answers = answers_of(&out);
        ensure!(
            answers.len() == times,
            "{}/{} asked {times} times and has {} answers",
            self.namespace,
            self.name,
            answers.len()
        );
        for answer in &answers {
            self.had(address, class, answer, SHORT);
            answer.times(SHORT).with_context(|| {
                format!(
                    "{}/{} at {address}, class {class}",
                    self.namespace, self.name
                )
            })?;
        }
        Ok(())
    }

    /// The times of every answer that this caller had to its end in a class.
    pub fn times(&self, class: &str) -> Vec<Times> {
        let answers = self.answers.lock().unwrap_or_else(PoisonError::into_inner);
        answers.get(class).cloned().unwrap_or_default()
    }

    /// How many answers of a model it had at `address`, and when the last one
    /// had come.
    pub fn answered_at(&self, address: &str) -> (u64, Option<jiff::Timestamp>) {
        let tally = self.tally.lock().unwrap_or_else(PoisonError::into_inner);
        let at = tally.answered.get(address);
        at.map_or((0, None), |(times, last)| (*times, Some(*last)))
    }

    /// How many times the door refused it.
    pub fn refused(&self) -> u64 {
        let tally = self.tally.lock().unwrap_or_else(PoisonError::into_inner);
        tally.refused
    }

    fn had(&self, address: &str, class: &str, answer: &Answer, tokens: usize) {
        let mut tally = self.tally.lock().unwrap_or_else(PoisonError::into_inner);
        // The door counts one by its status, however the rest of it came.
        if answer.status == 200 {
            let now = jiff::Timestamp::now();
            let at = tally.answered.entry(address.to_owned());
            let (times, last) = at.or_insert((0, now));
            (*times, *last) = (*times + 1, now);
        } else if (400..500).contains(&answer.status) {
            tally.refused += 1;
        }
        if let Ok(times) = answer.times(tokens) {
            let mut answers = self.answers.lock().unwrap_or_else(PoisonError::into_inner);
            answers.entry(class.to_owned()).or_default().push(times);
        }
    }

    /// The address, the header and the body of a request for a streamed answer
    /// of so many pieces.
    pub(super) fn request(address: &str, model: &str, class: &str, pieces: usize) -> [String; 3] {
        let body = json!({
            "model": model,
            "messages": [{ "role": "user", "content": "Where is my order?" }],
            "max_tokens": pieces,
            "ignore_eos": true,
            "stream": true,
            "stream_options": { "include_usage": true },
        });
        [
            format!("https://{}/{address}/v1/chat/completions", model_door::HOST),
            format!("{}: {class}", model_door::CLASS_HEADER),
            body.to_string(),
        ]
    }

    /// What `script` prints that asks, with [`ASK`], for streamed answers of so
    /// many pieces.
    fn runs(
        &self,
        script: &str,
        address: &str,
        model: &str,
        class: &str,
        pieces: usize,
    ) -> anyhow::Result<String> {
        let [url, class, body] = Self::request(address, model, class, pieces);
        let out = self.sh(script, &[&url, &class, &body])?;
        self.trace.seen(
            &format!("answers/{:03}-{}.txt", self.trace.next(), self.name),
            &format!(
                "{}/{} asked {url}\n{class}\n{body}\n\n{out}",
                self.namespace, self.name
            ),
        );
        Ok(out)
    }

    /// Asks every five seconds until the door answers with `status`: it reads
    /// new routes a while after Argo CD applied them.
    pub async fn until(
        &self,
        what: &str,
        address: &str,
        model: &str,
        class: &str,
        status: u16,
    ) -> anyhow::Result<Answer> {
        wait_until(what, minutes(3), || async {
            Ok(match self.ask(address, model, class) {
                Ok(answer) if answer.code == 0 && answer.status == status => Ok(answer),
                Ok(answer) => Err(answer.told()),
                Err(e) => Err(format!("{e:#}")),
            })
        })
        .await
    }

    /// Asks for an answer that comes piece by piece, up to [`TRIES`] times: a
    /// machine that was busy for a second can spoil one, and a door that holds
    /// answers back spoils them all. Every try is kept.
    pub async fn streams(
        &self,
        address: &str,
        model: &str,
        class: &str,
    ) -> anyhow::Result<Streamed> {
        let mut answered = Vec::new();
        let mut spoiled = Vec::new();
        loop {
            let tried = self.ask(address, model, class).and_then(|answer| {
                // Its request reached the model, however the answer came.
                answered.extend(answer.id());
                answer.streamed()
            });
            match tried {
                Ok(said) => {
                    let said = match spoiled.len() {
                        0 => said,
                        n => format!("{said} (try {}; before: {})", n + 1, spoiled.join("; ")),
                    };
                    return Ok(Streamed { answered, said });
                }
                Err(e) => spoiled.push(format!("{e:#}")),
            }
            ensure!(
                spoiled.len() < TRIES,
                "{}/{} at {address}, class {class}: none of {TRIES} answers came piece by piece: {}",
                self.namespace,
                self.name,
                spoiled.join("; ")
            );
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    /// Tries an address for five seconds, without a token: curl's exit code
    /// and the HTTP status.
    pub fn reach(&self, url: &str) -> anyhow::Result<(i32, String)> {
        let out = self.sh(
            "code=$(curl --silent -o /dev/null -w '%{http_code}' --max-time 5 \"$1\"); echo \"$? $code\"",
            &[url],
        )?;
        let mut words = out.split_whitespace();
        let code = words.next().unwrap_or_default();
        let code = code
            .parse()
            .with_context(|| format!("not curl's exit code: {out:?}"))?;
        Ok((code, words.next().unwrap_or("-").to_owned()))
    }
}

/// A pod that waits, with curl in it, as the restricted level of Kubernetes
/// admits it.
pub fn pod_with_curl(namespace: &str, runs_as: &str, name: &str) -> Value {
    json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": { "name": name, "namespace": namespace, "labels": { "app": "caller" } },
        "spec": {
            "serviceAccountName": runs_as,
            "automountServiceAccountToken": false,
            "terminationGracePeriodSeconds": 1,
            "securityContext": {
                "runAsNonRoot": true, "runAsUser": 10001, "runAsGroup": 10001,
                "seccompProfile": { "type": "RuntimeDefault" },
            },
            "containers": [{
                "name": "caller",
                "image": CURL,
                "command": ["sleep", "86400"],
                "resources": {
                    "requests": { "cpu": "10m", "memory": "16Mi" },
                    "limits": { "memory": "128Mi" },
                },
                "securityContext": {
                    "allowPrivilegeEscalation": false,
                    "capabilities": { "drop": ["ALL"] },
                },
            }],
        },
    })
}

/// An answer that came piece by piece, in words, and the ids of every request
/// that was answered on the way to it.
pub struct Streamed {
    pub answered: Vec<String>,
    pub said: String,
}

/// Each answer that [`Caller::keeps_asking`] had.
fn answers_of(out: &str) -> Vec<Answer> {
    let end = format!("\n{NEXT}\n");
    let answers = out.split_terminator(end.as_str());
    answers.map(Answer::of).collect()
}

/// What a request through the door came to.
#[derive(Debug, Clone, Default)]
pub struct Answer {
    /// Curl's exit code, which is 0 for an answer that came whole, and what
    /// it complained of.
    pub code: i32,
    complaint: String,
    pub status: u16,
    /// Seconds from the question to the first byte that came back, which is
    /// the headers', and to the last one.
    headers: f64,
    whole: f64,
    /// The node's uptime when it was asked.
    asked: f64,
    /// Every line, with the seconds from the question to its arrival in the
    /// caller's pod.
    lines: Vec<(f64, String)>,
}

impl Answer {
    /// From what [`ASK`] prints.
    fn of(out: &str) -> Self {
        let (first, rest) = out.split_once('\n').unwrap_or((out, ""));
        let words: Vec<f64> = first
            .split_whitespace()
            .map(|word| word.parse().unwrap_or(-1.0))
            .collect();
        let [code, status, headers, whole, asked] = words[..] else {
            return Self {
                code: -1,
                complaint: format!("the caller's script printed {out:?}"),
                ..Self::default()
            };
        };
        let mut answer = Self {
            code: code as i32,
            status: status as u16,
            headers,
            whole,
            asked,
            ..Self::default()
        };
        for line in rest.lines() {
            if let Some(complaint) = line.strip_prefix("! ") {
                answer.complaint.push_str(complaint);
            } else if let Some((stamp, line)) = line.split_once(' ') {
                let at = stamp.parse::<f64>().unwrap_or(-1.0) - asked;
                answer.lines.push((at, line.to_owned()));
            }
        }
        answer
    }

    pub fn body(&self) -> String {
        let lines: Vec<&str> = self.lines.iter().map(|(_, line)| line.as_str()).collect();
        lines.join("\n")
    }

    /// The answer in one line, for an error.
    pub fn told(&self) -> String {
        let answer = format!("HTTP {}: {}", self.status, self.body());
        if self.code == 0 {
            answer
        } else {
            format!(
                "curl ended with {} ({}), {answer}",
                self.code, self.complaint
            )
        }
    }

    /// The door's word for why it gave no answer.
    pub fn refusal(&self) -> String {
        let body: Value = serde_json::from_str(&self.body()).unwrap_or_default();
        body["error"]["code"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }

    /// The events of the stream, each with the time it came at.
    fn events(&self) -> impl Iterator<Item = (f64, &str)> {
        self.lines
            .iter()
            .filter_map(|(at, line)| Some((*at, line.strip_prefix("data:")?.trim())))
    }

    /// The request's id in the door's log: the server names its answer by the
    /// id that the door gave the request.
    pub fn id(&self) -> Option<String> {
        self.events().find_map(|(_, event)| {
            let event: Value = serde_json::from_str(event).ok()?;
            Some(event["id"].as_str()?.strip_prefix("chatcmpl-")?.to_owned())
        })
    }

    /// When each piece of a streamed answer came; an error when the answer did
    /// not come to its end.
    fn pieces(&self) -> anyhow::Result<Vec<f64>> {
        ensure!(self.code == 0 && self.status == 200, "{}", self.told());
        ensure!(
            self.events().last().is_some_and(|(_, e)| e == "[DONE]"),
            "the answer did not come to its end: {}",
            self.body()
        );
        let events = || self.events().map(|(_, event)| event);
        let failed = events().find(|event| {
            serde_json::from_str::<Value>(event).is_ok_and(|event| !event["error"].is_null())
        });
        ensure!(
            failed.is_none(),
            "the server ended the answer with an error: {}",
            failed.unwrap_or_default()
        );
        let pieces = self.events().filter(|(_, event)| {
            serde_json::from_str::<Value>(event).is_ok_and(|event| {
                event["choices"][0]["delta"]["content"]
                    .as_str()
                    .is_some_and(|text| !text.is_empty())
            })
        });
        Ok(pieces.map(|(at, _)| at).collect())
    }

    /// How many tokens the server says that the answer has.
    fn tokens(&self) -> Option<u64> {
        let said = self.events().filter_map(|(_, event)| {
            let event: Value = serde_json::from_str(event).ok()?;
            event["usage"]["completion_tokens"].as_u64()
        });
        said.last()
    }

    /// When its first token came, and how far apart the next ones were; an
    /// error when it does not have all the `tokens` that were asked for.
    fn times(&self, tokens: usize) -> anyhow::Result<Times> {
        let pieces = self.pieces()?;
        let has = self.tokens();
        ensure!(
            has == Some(tokens as u64),
            "the answer was to have {tokens} tokens, and the server says {has:?}: {}",
            self.body()
        );
        let [first, .., last] = pieces[..] else {
            bail!("the answer came in {} pieces", pieces.len());
        };
        Ok(Times {
            first,
            each: (last - first) / (pieces.len() - 1) as f64,
            asked: self.asked,
            ended: self.asked + self.lines.last().map_or(0.0, |(at, _)| *at),
        })
    }

    /// What the streamed answer was, in words; an error when it did not come
    /// piece by piece to its end.
    ///
    /// Only when the pieces reach the caller counts, from the first of them to
    /// the last. What comes before the first is the caller's connection and
    /// the door's own work, and the headers say nothing: something on the way
    /// may pass them and hold the rest back. The server gives a piece every
    /// [`APART`] seconds. How exactly they arrive depends on the machine, so a
    /// part of it is enough: half the time, a moment of its own for every
    /// fourth piece, and pieces in each quarter of the time, since a pause in
    /// the middle would stretch an answer that came in two lumps.
    pub fn streamed(&self) -> anyhow::Result<String> {
        let pieces = self.pieces()?;
        let count = pieces.len();
        ensure!(
            count >= PIECES / 2,
            "the answer came in {count} pieces: {}",
            self.body()
        );
        let (first, last) = (pieces[0], pieces[count - 1]);
        let mut moments = pieces.clone();
        moments.dedup();
        let said = format!(
            "{count} pieces at {} moments, the first after {first:.2} s and the last after {last:.2} s; its headers came after {:.2} s and its end after {:.2} s",
            moments.len(),
            self.headers,
            self.whole
        );
        ensure!(
            last - first >= APART * (count - 1) as f64 / 2.0,
            "the answer was held back on its way: {said}"
        );
        ensure!(
            moments.len() >= count / 4,
            "the answer came in bursts: {said}"
        );
        let quarter = (last - first) / 4.0;
        for n in 0..4 {
            let from = first + quarter * f64::from(n);
            ensure!(
                pieces.iter().any(|at| *at >= from && *at <= from + quarter),
                "nothing of the answer came for a quarter of its time: {said}"
            );
        }
        Ok(said)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the caller's script prints for an answer whose pieces came at
    /// these times.
    fn printed(at: impl IntoIterator<Item = f64>, end: &str) -> String {
        let asked = 1000.0;
        let mut out = format!("0 200 0.218922 1.496027 {asked:.2}\n");
        let mut last = asked;
        for at in at {
            last = asked + at;
            out.push_str(&format!(
                "{last:.2} data: {{\"id\":\"chatcmpl-9952db42\",\"choices\":[{{\"delta\":{{\"content\":\"word \"}}}}]}}\n{last:.2} \n"
            ));
        }
        out.push_str(&format!("{last:.2} {USAGE}\n{last:.2} {end}\n"));
        out
    }

    fn an_answer(at: impl IntoIterator<Item = f64>, end: &str) -> Answer {
        Answer::of(&printed(at, end))
    }

    /// Several answers of one run are told apart, each with its own times.
    #[test]
    fn each_answer_of_a_run_has_its_times() {
        let run = format!(
            "{}{NEXT}\n{}{NEXT}\n{}{NEXT}\n",
            printed(evenly(0.25, 0.02), END),
            printed(evenly(1.5, 0.05), END),
            printed(evenly(0.25, 0.02), "")
        );
        let answers = answers_of(&run);
        assert_eq!(answers.len(), 3);
        for (answer, (first, each)) in answers.iter().zip([(0.25, 0.02), (1.5, 0.05)]) {
            let times = answer.times(64).expect("whole");
            assert!((times.first - first).abs() < 0.01, "{times:?}");
            assert!((times.each - each).abs() < 0.001, "{times:?}");
        }
        assert!(answers[2].times(64).is_err(), "it did not come to its end");
        assert!(answers_of("").is_empty());
    }

    fn evenly(from: f64, apart: f64) -> impl Iterator<Item = f64> {
        (0..64).map(move |n| from + apart * f64::from(n))
    }

    const END: &str = "data: [DONE]";
    const USAGE: &str = r#"data: {"usage":{"completion_tokens":64},"choices":[]}"#;

    /// Only an answer with every token that was asked for, and no error on
    /// the way, is one.
    #[test]
    fn an_answer_that_is_cut_short_or_fails_is_none() {
        let whole = printed(evenly(0.25, 0.02), END);
        let times = Answer::of(&whole).times(64).expect("whole");
        assert!((times.asked - 1000.0).abs() < 0.01, "{times:?}");
        assert!((times.ended - 1001.51).abs() < 0.01, "{times:?}");
        let why = |out: &str, tokens| {
            let answer = Answer::of(out).times(tokens);
            answer.expect_err("not whole").to_string()
        };
        assert!(why(&whole, 65).starts_with("the answer was to have 65 tokens"));
        let unsaid = whole.replace("completion_tokens", "other");
        assert!(why(&unsaid, 64).contains("the server says None"));
        let error = r#"data: {"error":{"message":"gone"}}"#;
        let failed = whole.replace(END, &format!("{error}\n1001.51 {END}"));
        assert!(why(&failed, 64).starts_with("the server ended the answer with an error"));
    }

    #[test]
    fn a_streamed_answer_comes_piece_by_piece_to_its_end() {
        let answer = an_answer(evenly(0.22, 0.02), END);
        assert_eq!(
            answer.streamed().expect("streamed"),
            "64 pieces at 64 moments, the first after 0.22 s and the last after 1.48 s; its headers came after 0.22 s and its end after 1.50 s"
        );
        assert_eq!(answer.id().as_deref(), Some("9952db42"));
        let why = |answer: Answer| answer.streamed().expect_err("not streamed").to_string();
        assert!(why(an_answer(evenly(0.22, 0.02), "")).starts_with("the answer did not come"));
        assert!(why(an_answer([0.22], END)).starts_with("the answer came in 1 pieces"));
    }

    /// Its headers came as early as a streamed answer's, by curl's own time,
    /// and its body was held until the server had ended.
    #[test]
    fn an_answer_with_early_headers_and_a_late_body_is_not_streamed() {
        let held = an_answer(evenly(1.49, 0.0), END);
        assert!(held.headers < 0.25 && held.whole - held.headers > 1.0);
        let why = held.streamed().expect_err("held back").to_string();
        assert!(
            why.starts_with("the answer was held back on its way"),
            "{why}"
        );
        // So is one that was held and then came a little at a time.
        let late = an_answer(evenly(1.2, 0.005), END);
        assert!(late.streamed().is_err());
    }

    /// The caller's connection or the door's fetch of keys may take long: that
    /// is not the stream's time.
    #[test]
    fn a_late_first_piece_before_a_true_stream_is_streamed() {
        an_answer(evenly(5.0, 0.02), END)
            .streamed()
            .expect("streamed");
    }

    #[test]
    fn an_answer_in_bursts_or_with_a_long_gap_is_not_streamed() {
        let bursts = an_answer((0..64).map(|n| 0.22 + 0.4 * f64::from(n / 16)), END);
        let why = bursts.streamed().expect_err("bursts").to_string();
        assert!(why.starts_with("the answer came in bursts"), "{why}");
        let gap = (0..64).map(|n| 0.22 + 0.01 * f64::from(n) + if n > 31 { 1.0 } else { 0.0 });
        let why = an_answer(gap, END)
            .streamed()
            .expect_err("a gap")
            .to_string();
        assert!(why.starts_with("nothing of the answer came"), "{why}");
    }

    #[test]
    fn a_refusal_and_a_failed_try_are_told() {
        let refused = Answer::of(
            "0 403 0.01 0.01 77.10\n77.12 {\"error\":{\"code\":\"caller_not_allowed\"}}\n",
        );
        assert_eq!(
            (refused.status, refused.refusal().as_str()),
            (403, "caller_not_allowed")
        );
        assert!(refused.streamed().is_err());
        let mut cut = an_answer(evenly(0.22, 0.02), "");
        (cut.code, cut.complaint) = (18, "transfer closed".to_owned());
        assert_eq!(cut.id().as_deref(), Some("9952db42"));
        let why = cut.streamed().expect_err("cut").to_string();
        assert!(
            why.starts_with("curl ended with 18 (transfer closed), HTTP 200"),
            "{why}"
        );
        let failed = Answer::of("28 000 0.000000 60.0 77.10\n! curl: (28) timed out\n");
        assert_eq!(
            (failed.code, failed.complaint.as_str()),
            (28, "curl: (28) timed out")
        );
        assert_eq!(Answer::of("").code, -1);
    }
}
