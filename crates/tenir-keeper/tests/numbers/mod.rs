// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A Prometheus with the numbers of `growth/answers` while it serves.
//!
//! Its series are those of a real one, which `src/model/live/answers` keeps:
//! each name, each label and how fast each count grew, from the pages that a
//! router, a model server and a door had on a cluster. Here they go on for as
//! long as a test asks for, under the names of this model. The class whose calls
//! the router refused there is left out, with its calls at the door and at the
//! server.

use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{Value, json};
use tenir_record::values::Timestamp;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const ROUTERS: &str = include_str!("../../src/model/live/answers/routers.json");
const DOOR: &str = include_str!("../../src/model/live/answers/door.json");
const SERVERS: &str = include_str!("../../src/model/live/answers/servers.json");

/// The priority of the class that is left out.
const REFUSED: &str = "90";

type Time = Vec<(jiff::Timestamp, jiff::Timestamp)>;

/// What the callers send in the day that ends then: of each class, by its
/// priority, how many tokens a prompt has and how many calls there are.
type Sends = Box<dyn Fn(jiff::Timestamp) -> Vec<(i32, u32, u64)> + Send>;

/// How long, and how many calls of that length.
type Counts = Vec<(u32, u64)>;

/// What it says, and when.
#[derive(Default)]
pub struct Says {
    /// The version of the model.
    pub version: String,
    /// The one before it, beside which it took over: its calls came as they
    /// were promised.
    pub before: Option<String>,
    /// They came as late as those of the new one.
    pub before_too: bool,
    /// Half as many came to it.
    pub fewer_before: bool,
    /// When its calls were those of its proof, which came late too.
    pub proof_before: Time,
    /// The server has so many copies beside its first, which share its calls.
    pub more_copies: u8,
    /// The class that is left out is there too, and its calls are answered.
    pub second: bool,
    /// What time it is, when it is not now.
    pub clock: Option<jiff::Timestamp>,
    /// A tenth of the calls of the class chat has its first token too late.
    pub slow: Time,
    /// Next to no calls come.
    pub quiet: Time,
    /// One in twenty callers of the class chat leaves.
    pub left: Time,
    /// When the process of the server started again, or that of the router:
    /// what it counts begins with nothing.
    pub restarted: Vec<jiff::Timestamp>,
    pub router_restarted: Vec<jiff::Timestamp>,
    /// The router does not answer it.
    pub router_down: Time,
    /// It does not look for the server.
    pub no_server: bool,
    /// When another pod took the place of the server's.
    pub replaced: Option<jiff::Timestamp>,
    /// It answers nobody.
    pub silent: bool,
    /// It does not answer for the hour that ended then.
    pub fails_for: Option<jiff::Timestamp>,
    /// What it has of the hour that ended then makes no sense.
    pub nonsense_for: Option<jiff::Timestamp>,
    /// It has no number of any pod.
    pub empty: bool,
    /// Without it nobody counted how long a call is.
    pub sends: Option<Sends>,
}

#[derive(Clone, Default)]
pub struct Numbers(Arc<Mutex<Says>>);

impl Numbers {
    pub fn says(&self) -> MutexGuard<'_, Says> {
        self.0.lock().unwrap()
    }

    pub async fn serve(&self) -> MockServer {
        let server = MockServer::start().await;
        let answers = Mock::given(wiremock::matchers::path("/api/v1/query"));
        answers.respond_with(self.clone()).mount(&server).await;
        server
    }
}

fn during(times: &Time, at: jiff::Timestamp) -> bool {
    times.iter().any(|(from, to)| *from < at && at <= *to)
}

impl Says {
    /// What `series` counts more in the minute until `at` than before it.
    fn grew(&self, series: &Value, at: jiff::Timestamp, before: bool) -> f64 {
        let of = |label: &str| series["metric"][label].as_str().unwrap_or_default();
        let count = |sample: &Value| sample[1].as_str().unwrap().parse::<f64>().unwrap();
        let values = series["values"].as_array().unwrap();
        // The door's refusals are of other models.
        if matches!(of("envoy_response_code_class"), "4" | "5") {
            return 0.0;
        }
        let mut grew = (count(values.last().unwrap()) - count(&values[0])) * 6.0;
        let calls = if self.second { 240.0 } else { 200.0 };
        let (name, chat) = (of("__name__"), of("priority") == "100");
        // The routers counted 240 calls, 40 of them of the class that is left
        // out. The door had 20 beside them, of one version by its name.
        grew *= match of("envoy_route") {
            route if route.contains('@') => 0.0,
            "" if name.starts_with("envoy_") => calls / 260.0,
            "" if !name.starts_with("vllm:") => 1.0,
            _ => calls / 240.0,
        };
        let in_time = of("le").parse::<f64>().is_ok_and(|le| le <= 1.0);
        let late = if before {
            &self.proof_before
        } else {
            &self.slow
        };
        if name.contains("ttft") && chat && in_time && during(late, at) {
            grew *= 0.9;
        }
        if name == "llm_d_epp_request_total" && chat && during(&self.left, at) {
            grew *= 1.05;
        }
        if during(&self.quiet, at) {
            grew *= 0.0005;
        }
        grew
    }

    /// The series of `answer` over the hour until `end`, and a little before.
    fn until(&self, answer: &str, end: jiff::Timestamp, query: &str) -> Value {
        let before = self.before.as_ref().filter(|id| query.contains(*id));
        let answer = answer
            .replace("tenir-models-support", "tenir-models-growth")
            .replace("support/support-assistant", "growth/answers")
            .replace("support-assistant", "answers")
            .replace("16079bba", before.unwrap_or(&self.version));
        let mut answer: Value = serde_json::from_str(&answer).unwrap();
        let all = answer["data"]["result"].as_array_mut().unwrap();
        all.retain(|series| {
            let metric = &series["metric"];
            let refusals = metric["__name__"] == "llm_d_epp_request_error_total";
            metric["priority"] != REFUSED || (self.second && !refusals)
        });
        let is_server = |series: &Value| series["metric"]["job"] == "tenir-servers";
        let mut other: Vec<Value> = Vec::new();
        for n in 0..self.more_copies {
            let of_it = all.iter().filter(|series| is_server(series)).cloned();
            other.extend(of_it.map(|mut series| {
                series["metric"]["pod"] = json!(format!("copy-{n}"));
                series
            }));
        }
        if self.replaced.is_some() {
            other.extend(all.iter().filter(|series| is_server(series)).cloned());
            for series in &mut other {
                series["metric"]["pod"] = json!("another");
            }
        }
        all.extend(other);
        all.retain(|series| !self.empty && !(self.no_server && is_server(series)));
        for series in all.iter_mut() {
            let is_other = series["metric"]["pod"] == "another";
            let is_there = |at: jiff::Timestamp| {
                let replaced = self.replaced.filter(|_| is_server(series));
                replaced.is_none_or(|replaced| (at > replaced) == is_other)
            };
            let is_router = series["metric"]["job"] == "tenir-routers";
            let is_down = |at| is_router && during(&self.router_down, at);
            let restarted = |at: jiff::Timestamp| {
                let of_server = self.restarted.iter().filter(|_| is_server(series));
                let of_router = self.router_restarted.iter().filter(|_| is_router);
                of_server
                    .chain(of_router)
                    .any(|again| *again <= at && at.duration_since(*again).as_secs() < 60)
            };
            // One that goes up and down, or says whether a pod was read, stays.
            let mut count = 1_000.0;
            let first: f64 = series["values"][0][1].as_str().unwrap().parse().unwrap();
            let name = series["metric"]["__name__"].as_str().unwrap();
            let is_up = name == "up";
            let level = is_up || name.ends_with("_running");
            let nonsense = self.nonsense_for == Some(end);
            let samples = (0..=65).rev().filter_map(|minute| {
                let at = end - jiff::SignedDuration::from_mins(minute);
                if restarted(at) {
                    count = 0.0;
                }
                let grew = self.grew(series, at, before.is_some() && !self.before_too);
                let fewer = before.is_some() && self.fewer_before;
                let grew = if fewer { grew / 2.0 } else { grew };
                let copies = if is_server(series) {
                    self.more_copies
                } else {
                    0
                };
                count += grew / f64::from(copies + 1);
                let value = match level {
                    _ if nonsense => -1.0,
                    true if is_up && is_down(at) => 0.0,
                    true => first,
                    false => (count + 1e-6).floor(),
                };
                let is_read = is_there(at) && (is_up || !is_down(at));
                is_read.then(|| json!([at.as_second(), value.to_string()]))
            });
            let samples: Vec<Value> = samples.collect();
            series["values"] = samples.into();
        }
        all.retain(|series| !series["values"].as_array().unwrap().is_empty());
        answer
    }
}

/// The edges of a server for tokens, and those of a router for bytes.
const TOKENS: [u32; 15] = [
    1, 2, 5, 10, 20, 50, 100, 200, 500, 1_000, 2_000, 5_000, 10_000, 20_000, 50_000,
];
const BYTES: [u32; 12] = [
    64, 128, 256, 512, 1_024, 2_048, 4_096, 8_192, 16_384, 32_768, 65_536, 131_072,
];
/// How many bytes of a call are a token of its prompt.
const BYTES_EACH: u32 = 4;

impl Says {
    /// The lengths of the day until `end`: as the servers count them in tokens,
    /// or as the routers do in bytes. All calls come in its last ten minutes.
    fn sent(&self, end: jiff::Timestamp, of_routers: bool) -> Value {
        let sends = self.sends.as_ref().map(|sends| sends(end));
        let sends = sends.unwrap_or_default();
        let mut series = Vec::new();
        let mut add = |labels: &[(&str, &str)], all: u64| {
            let pod = json!({
                "pod": if of_routers { "router" } else { "server" },
                "version": format!("answers-{}", self.version),
            });
            let mut metric = pod.as_object().unwrap().clone();
            metric.extend(labels.iter().map(|(k, v)| ((*k).to_owned(), json!(v))));
            let samples = (0..=145).rev().map(|n| {
                let at = end - jiff::SignedDuration::from_mins(10 * n);
                let value = if n == 0 || labels[0].1 == "up" {
                    all
                } else {
                    0
                };
                json!([at.as_second(), value.to_string()])
            });
            series.push(json!({ "metric": metric, "values": samples.collect::<Vec<_>>() }));
        };
        add(&[("__name__", "up")], 1);
        let edges: &[u32] = if of_routers { &BYTES } else { &TOKENS };
        // Of each name, or priority, the lengths that it counts.
        let mut of: Vec<(&str, String, Counts)> = Vec::new();
        if of_routers {
            for (priority, tokens, calls) in &sends {
                let bytes = vec![(tokens * BYTES_EACH, *calls)];
                of.push(("priority", priority.to_string(), bytes));
            }
        } else {
            let prompts = sends.iter().map(|(_, tokens, calls)| (*tokens, *calls));
            let answers = sends.iter().map(|(_, _, calls)| (300, *calls));
            let name = |of: &str| format!("vllm:request_{of}_tokens");
            of.push(("__name__", name("prompt"), prompts.collect()));
            of.push(("__name__", name("generation"), answers.collect()));
        }
        for (label, is, lengths) in of {
            let named = |end: &str| match label {
                "priority" => is.clone(),
                _ => format!("{is}{end}"),
            };
            let within = |edge: u32| lengths.iter().filter(move |(length, _)| *length <= edge);
            for edge in edges {
                let calls = within(*edge).map(|(_, calls)| calls).sum();
                add(
                    &[(label, &named("_bucket")), ("le", &format!("{edge}.0"))],
                    calls,
                );
            }
            let calls = lengths.iter().map(|(_, calls)| calls).sum();
            add(&[(label, &named("_bucket")), ("le", "+Inf")], calls);
            let sum = lengths
                .iter()
                .map(|(length, calls)| u64::from(*length) * calls);
            add(&[(label, &named("_sum"))], sum.sum());
        }
        json!({ "status": "success", "data": { "resultType": "matrix", "result": series } })
    }
}

impl Respond for Numbers {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let says = self.says();
        if says.silent {
            return ResponseTemplate::new(503);
        }
        let of = |name: &str| {
            let mut pairs = request.url.query_pairs();
            let (_, value) = pairs.find(|(key, _)| key == name)?;
            Some(value.into_owned())
        };
        let query = of("query").unwrap();
        if query == "time()" {
            let now = says.clock.unwrap_or_else(jiff::Timestamp::now).as_second();
            return ResponseTemplate::new(200).set_body_json(json!({
                "status": "success",
                "data": { "resultType": "scalar", "result": [now, now.to_string()] },
            }));
        }
        let end = Timestamp::parse(&of("time").unwrap()).unwrap().as_jiff();
        if says.fails_for == Some(end) {
            return ResponseTemplate::new(503);
        }
        let of_routers = query.contains("request_size_bytes");
        if of_routers || query.contains("request_prompt_tokens") {
            return ResponseTemplate::new(200).set_body_json(says.sent(end, of_routers));
        }
        let answer = if query.contains("ttft") {
            ROUTERS
        } else if query.contains("envoy_http") {
            DOOR
        } else {
            SERVERS
        };
        ResponseTemplate::new(200).set_body_json(says.until(answer, end, &query))
    }
}
