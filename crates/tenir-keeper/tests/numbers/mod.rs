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

type Time = Option<(jiff::Timestamp, jiff::Timestamp)>;

/// What it says, and when.
#[derive(Default)]
pub struct Says {
    /// The version of the model.
    pub version: String,
    /// What time it is, when it is not now.
    pub clock: Option<jiff::Timestamp>,
    /// A tenth of the calls of the class chat has its first token too late.
    pub slow: Time,
    /// Next to no calls come.
    pub quiet: Time,
    /// One in twenty callers of the class chat leaves.
    pub left: Time,
    /// It answers nobody.
    pub silent: bool,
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

fn during(time: Time, at: jiff::Timestamp) -> bool {
    time.is_some_and(|(from, to)| from < at && at <= to)
}

impl Says {
    /// What `series` counts more in the minute until `at` than before it.
    fn grew(&self, series: &Value, at: jiff::Timestamp) -> f64 {
        let of = |label: &str| series["metric"][label].as_str().unwrap_or_default();
        let count = |sample: &Value| sample[1].as_str().unwrap().parse::<f64>().unwrap();
        let values = series["values"].as_array().unwrap();
        // The door's refusals are of other models.
        if matches!(of("envoy_response_code_class"), "4" | "5") {
            return 0.0;
        }
        let mut grew = (count(values.last().unwrap()) - count(&values[0])) * 6.0;
        let (name, chat) = (of("__name__"), of("priority") == "100");
        // The routers counted 240 calls, 40 of them of the class that is left
        // out. The door had 20 beside them, of one version by its name.
        grew *= match of("envoy_route") {
            route if route.contains('@') => 0.0,
            "" if name.starts_with("envoy_") => 200.0 / 260.0,
            "" if !name.starts_with("vllm:") => 1.0,
            _ => 200.0 / 240.0,
        };
        let in_time = of("le").parse::<f64>().is_ok_and(|le| le <= 1.0);
        if name.contains("ttft") && chat && in_time && during(self.slow, at) {
            grew *= 0.9;
        }
        if name == "llm_d_epp_request_total" && chat && during(self.left, at) {
            grew *= 1.05;
        }
        if during(self.quiet, at) {
            grew *= 0.0005;
        }
        grew
    }

    /// The series of `answer` over the hour until `end`, and a little before.
    fn until(&self, answer: &str, end: jiff::Timestamp) -> Value {
        let answer = answer
            .replace("tenir-models-support", "tenir-models-growth")
            .replace("support/support-assistant", "growth/answers")
            .replace("support-assistant", "answers")
            .replace("16079bba", &self.version);
        let mut answer: Value = serde_json::from_str(&answer).unwrap();
        let all = answer["data"]["result"].as_array_mut().unwrap();
        all.retain(|series| series["metric"]["priority"] != REFUSED);
        for series in all {
            // One that goes up and down, or says whether a pod was read, stays.
            let mut count = 1_000.0;
            let first: f64 = series["values"][0][1].as_str().unwrap().parse().unwrap();
            let name = series["metric"]["__name__"].as_str().unwrap();
            let level = name == "up" || name.ends_with("_running");
            let samples = (0..=65).rev().map(|minute| {
                let at = end - jiff::SignedDuration::from_mins(minute);
                count += self.grew(series, at);
                let value = if level { first } else { (count + 1e-6).floor() };
                json!([at.as_second(), value.to_string()])
            });
            series["values"] = samples.collect();
        }
        answer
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
        let answer = if query.contains("ttft") {
            ROUTERS
        } else if query.contains("envoy_http") {
            DOOR
        } else {
            SERVERS
        };
        ResponseTemplate::new(200).set_body_json(says.until(answer, end))
    }
}
