// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A pod that calls the door in front of models as one service account, and
//! what its answers were.

use std::time::Duration;

use anyhow::{Context, ensure};
use serde_json::{Value, json};
use tenir_packs::render::model_door;

use super::watch::Trace;
use super::{APPLY, minutes};
use crate::cluster::{Cluster, wait_until};

/// What the callers' pods run: curl's own image.
const CURL: &str = "quay.io/curl/curl:8.24.0@sha256:7e4453d5b75226300a567e6b7b865d8c0da503d1550bbf5cd57849d69c8d9d4c";

/// How many pieces a question asks for, each one token of the model.
const PIECES: usize = 64;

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

/// A pod that calls the door as one service account.
pub struct Caller<'a> {
    cluster: &'a Cluster,
    trace: &'a Trace,
    pub namespace: String,
    /// The pod's name.
    pub name: String,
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
        let pod = json!({ "apiVersion": "v1", "kind": "List", "items": [
            {
                "apiVersion": "v1",
                "kind": "ConfigMap",
                "metadata": { "name": model_door::CA_CONFIG_MAP, "namespace": namespace },
                "data": { "ca.crt": authority },
            },
            {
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
                            "limits": { "memory": "64Mi" },
                        },
                        "securityContext": {
                            "allowPrivilegeEscalation": false,
                            "capabilities": { "drop": ["ALL"] },
                        },
                        "volumeMounts": [{ "name": "door", "mountPath": "/run/door", "readOnly": true }],
                    }],
                    "volumes": [{ "name": "door", "projected": { "sources": [
                        { "serviceAccountToken": {
                            "audience": model_door::AUDIENCE, "expirationSeconds": 3600, "path": "token",
                        } },
                        { "configMap": { "name": model_door::CA_CONFIG_MAP } },
                    ] } }],
                },
            },
        ] });
        cluster.kubectl_with(&APPLY, Some(pod.to_string().as_bytes()))?;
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
        })
    }

    fn sh(&self, script: &str, arguments: &[&str]) -> anyhow::Result<String> {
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
    /// such as `support/assistant`, in a class.
    pub fn ask(&self, address: &str, model: &str, class: &str) -> anyhow::Result<Answer> {
        let url = format!("https://{}/{address}/v1/chat/completions", model_door::HOST);
        let class = format!("{}: {class}", model_door::CLASS_HEADER);
        let body = json!({
            "model": model,
            "messages": [{ "role": "user", "content": "Where is my order?" }],
            "max_tokens": PIECES,
            "ignore_eos": true,
            "stream": true,
            "stream_options": { "include_usage": true },
        })
        .to_string();
        let out = self.sh(ASK, &[&url, &class, &body])?;
        self.trace.write(
            &format!("answers/{:03}-{}.txt", self.trace.next(), self.name),
            &format!(
                "{}/{} asked {url}\n{class}\n{body}\n\n{out}",
                self.namespace, self.name
            ),
        );
        let answer = Answer::of(&out);
        ensure!(
            answer.code == 0,
            "{}/{} asked {url}, and curl ended with {}: {}",
            self.namespace,
            self.name,
            answer.code,
            answer.complaint
        );
        Ok(answer)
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
                Ok(answer) if answer.status == status => Ok(answer),
                Ok(answer) => Err(format!("HTTP {}: {}", answer.status, answer.body())),
                Err(e) => Err(format!("{e:#}")),
            })
        })
        .await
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

/// What a request through the door came to.
#[derive(Debug, Clone, Default)]
pub struct Answer {
    /// Curl's exit code, and what it complained of.
    code: i32,
    complaint: String,
    pub status: u16,
    /// Seconds from the question to the first byte that came back, which is
    /// the headers', and to the last one.
    headers: f64,
    whole: f64,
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
    pub fn id(&self) -> anyhow::Result<String> {
        self.events()
            .find_map(|(_, event)| {
                let event: Value = serde_json::from_str(event).ok()?;
                Some(event["id"].as_str()?.strip_prefix("chatcmpl-")?.to_owned())
            })
            .context("the answer names no id")
    }

    /// What the streamed answer was, in words; an error when it did not come
    /// piece by piece to its end.
    ///
    /// Only when the pieces reach the caller counts. The headers say nothing:
    /// something on the way may pass them and hold the rest back.
    /// [`PIECES`] of them come 20 ms apart, so the first is there long before
    /// the last, and each at a moment of its own. How exact that is depends
    /// on the machine, so a part of it is enough: the first piece in the first
    /// half of the time, a moment for every fourth piece at least, and pieces
    /// in each quarter of the time from the first to the last.
    pub fn streamed(&self) -> anyhow::Result<String> {
        let body = self.body();
        ensure!(self.status == 200, "HTTP {}: {body}", self.status);
        ensure!(
            self.events().last().is_some_and(|(_, e)| e == "[DONE]"),
            "the answer did not come to its end: {body}"
        );
        let pieces: Vec<f64> = self
            .events()
            .filter(|(_, event)| {
                serde_json::from_str::<Value>(event).is_ok_and(|event| {
                    event["choices"][0]["delta"]["content"]
                        .as_str()
                        .is_some_and(|text| !text.is_empty())
                })
            })
            .map(|(at, _)| at)
            .collect();
        let count = pieces.len();
        ensure!(
            count >= PIECES / 2,
            "the answer came in {count} pieces: {body}"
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
            first <= last / 2.0,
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
    fn an_answer(at: impl IntoIterator<Item = f64>, end: &str) -> Answer {
        let asked = 1000.0;
        let mut out = format!("0 200 0.218922 1.496027 {asked:.2}\n");
        let mut last = asked;
        for at in at {
            last = asked + at;
            out.push_str(&format!(
                "{last:.2} data: {{\"id\":\"chatcmpl-9952db42\",\"choices\":[{{\"delta\":{{\"content\":\"word \"}}}}]}}\n{last:.2} \n"
            ));
        }
        out.push_str(&format!("{last:.2} {end}\n"));
        Answer::of(&out)
    }

    fn evenly(from: f64, apart: f64) -> impl Iterator<Item = f64> {
        (0..64).map(move |n| from + apart * f64::from(n))
    }

    const END: &str = "data: [DONE]";

    #[test]
    fn a_streamed_answer_comes_piece_by_piece_to_its_end() {
        let answer = an_answer(evenly(0.22, 0.02), END);
        assert_eq!(
            answer.streamed().expect("streamed"),
            "64 pieces at 64 moments, the first after 0.22 s and the last after 1.48 s; its headers came after 0.22 s and its end after 1.50 s"
        );
        assert_eq!(answer.id().expect("an id"), "9952db42");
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
        let late = an_answer(evenly(1.2, 0.01), END);
        assert!(late.streamed().is_err());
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
        let failed = Answer::of("28 000 0.000000 60.0 77.10\n! curl: (28) timed out\n");
        assert_eq!(
            (failed.code, failed.complaint.as_str()),
            (28, "curl: (28) timed out")
        );
        assert_eq!(Answer::of("").code, -1);
    }
}
