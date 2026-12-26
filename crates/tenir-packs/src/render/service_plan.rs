// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the checks of a service send and how they judge it: the file that
//! `tenir service-proof` reads, made from the promise that was accepted with
//! a version, and the arguments that the checks run it with.
//!
//! It is made here alone, so that the file on the cluster, the Jobs that read
//! it and what the keeper expects of them come from one promise. That
//! promise's digest is [`ServicePromise::digest`], which names both.

use serde::{Deserialize, Serialize};
use tenir_record::Name;
use tenir_record::agent::UrlPath;
use tenir_record::scenario::{Check, During, Method};
use tenir_record::service::ServicePromise;
use tenir_record::workload::PassRule;

/// The command that runs a service's checks.
pub const COMMAND: &str = "service-proof";

/// Where a check's pod mounts its plan, and the file's name there, which is
/// also its key in the ConfigMap.
pub const PLAN_DIR: &str = "/plan";
pub const PLAN_FILE: &str = "plan.json";

/// How long one request may take beyond the answer it waits for, to be sent
/// and judged. The record counts the same when it asks whether a round can be
/// over before the next one starts.
pub const BESIDE_THE_ANSWER_MS: u64 = 1_000;

/// How long a check looks for the service's address before it says that it
/// could not try.
pub const ADDRESS_WITHIN_SECONDS: u64 = 10;

/// How long a check's pod may take from the creation of its Job to the start
/// of the command: the wait for a node, and the pull of Tenir's image.
const START_SECONDS: u64 = 300;

/// What the checks of one promise send and how they judge it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    /// How long one answer may take, to its last byte.
    pub answer_within_ms: u64,
    /// How many rounds the pass rule looks back over, which is how many a
    /// proof runs.
    pub rounds: u32,
    /// How many of them each scenario must pass.
    pub must_pass: u32,
    pub scenarios: Vec<PlanScenario>,
}

/// One request, and what its answer must be.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanScenario {
    pub name: Name,
    pub method: Method,
    pub path: UrlPath,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    pub status: u16,
    /// The expression that the answer's body must match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    /// Whether it runs in proofs alone, and never on the schedule.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub proof_only: bool,
}

impl Plan {
    /// The plan of `promise`. Without a pass rule, as in a draft, one round
    /// runs and must pass.
    pub fn of(promise: &ServicePromise) -> Result<Self, String> {
        let pass = promise.pass.unwrap_or(PassRule { passes: 1, runs: 1 });
        let scenarios = promise
            .scenarios
            .iter()
            .map(|(name, scenario)| {
                let Check::Answer(answer) = &scenario.check else {
                    return Err(format!(
                        "the scenario {name} has no check on its answer: write check: {{ answer: {{ status: 200 }} }}"
                    ));
                };
                let request = &scenario.request;
                Ok(PlanScenario {
                    name: name.clone(),
                    method: request.method,
                    path: request.path.clone(),
                    content_type: request
                        .content_type
                        .clone()
                        .or_else(|| request.body.as_deref().and_then(json_type)),
                    body: request.body.clone(),
                    status: answer.status,
                    pattern: answer.body.clone(),
                    proof_only: scenario.during == Some(During::Proof),
                })
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            answer_within_ms: promise.answer_within.millis(),
            rounds: pass.runs,
            must_pass: pass.passes,
            scenarios,
        })
    }

    /// The file's text. The same promise gives the same bytes.
    pub fn text(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|e| unreachable!("a plan is JSON: {e}"))
            + "\n"
    }

    /// The scenarios of a round: all of them in a proof, and on the schedule
    /// (`cadence`) those that are not kept to proofs.
    pub fn round(&self, cadence: bool) -> impl Iterator<Item = &PlanScenario> {
        self.scenarios
            .iter()
            .filter(move |scenario| !(cadence && scenario.proof_only))
    }

    /// How many of `rounds` rounds each scenario must pass, at the share that
    /// the pass rule asks for.
    pub fn must_pass_of(&self, rounds: u32) -> u32 {
        PassRule {
            passes: self.must_pass,
            // The file is only as sound as what wrote it.
            runs: self.rounds.max(1),
        }
        .required_of(rounds)
    }

    /// The longest that one request may take, with its judgment.
    pub fn request_ms(&self) -> u64 {
        self.answer_within_ms.saturating_add(BESIDE_THE_ANSWER_MS)
    }

    /// The longest that `rounds` rounds may take, in seconds, from the start
    /// of the command to its result.
    pub fn longest_seconds(&self, rounds: u32, cadence: bool) -> u64 {
        let requests = u64::try_from(self.round(cadence).count())
            .unwrap_or(u64::MAX)
            .saturating_mul(u64::from(rounds));
        self.request_ms()
            .saturating_mul(requests)
            .div_ceil(1_000)
            .saturating_add(ADDRESS_WITHIN_SECONDS)
    }

    /// The deadline of a Job that runs `rounds` rounds.
    ///
    /// Kubernetes counts it from the start of the Job, with the wait for a
    /// node and the pull of the image in it. The command counts
    /// [`Self::longest_seconds`] from its own start, and does not know when
    /// the Job began. So it ends before the deadline when its pod started
    /// within five minutes. When the pod took longer, the deadline may end
    /// it: Kubernetes tells it to stop, and it says what it knows by then.
    pub fn job_seconds(&self, rounds: u32, cadence: bool) -> u64 {
        self.longest_seconds(rounds, cadence)
            .saturating_add(START_SECONDS)
    }
}

/// The arguments of a check of the service at `url`: `rounds` rounds of every
/// scenario, or of those of the schedule (`cadence`).
pub fn arguments(url: &str, rounds: u32, cadence: bool) -> Vec<String> {
    let mut arguments = vec![
        COMMAND.to_owned(),
        "--url".to_owned(),
        url.to_owned(),
        "--plan".to_owned(),
        format!("{PLAN_DIR}/{PLAN_FILE}"),
        "--rounds".to_owned(),
        rounds.to_string(),
    ];
    if cadence {
        arguments.push("--cadence".to_owned());
    }
    arguments
}

/// The type of a body that names none: JSON's, when it is JSON.
fn json_type(body: &str) -> Option<String> {
    serde_json::from_str::<serde::de::IgnoredAny>(body)
        .is_ok()
        .then(|| "application/json".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn promise(yaml: &str) -> ServicePromise {
        serde_saphyr::from_str(yaml).unwrap()
    }

    const SHOP: &str = r#"
answerWithin: 300ms
pass: 4 of 5
scenarios:
  browse:
    request: { path: /items }
    check: { answer: { status: 200 } }
  import:
    request: { method: PUT, path: /stock, body: "a,b", contentType: text/csv }
    check: { answer: { status: 204 } }
  pay:
    during: proof
    request: { method: POST, path: /pay, body: '{"order":"test-0001"}' }
    check: { answer: { status: 200, body: '"paid":\s*true' } }
"#;

    #[test]
    fn a_plan_says_what_the_promise_says() {
        let plan = Plan::of(&promise(SHOP)).unwrap();
        let wanted = serde_json::json!({
            "answerWithinMs": 300,
            "rounds": 5,
            "mustPass": 4,
            "scenarios": [
                { "name": "browse", "method": "GET", "path": "/items", "status": 200 },
                { "name": "import", "method": "PUT", "path": "/stock", "contentType": "text/csv",
                  "body": "a,b", "status": 204 },
                { "name": "pay", "method": "POST", "path": "/pay", "contentType": "application/json",
                  "body": "{\"order\":\"test-0001\"}", "status": 200, "pattern": "\"paid\":\\s*true",
                  "proofOnly": true },
            ],
        });
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&plan.text()).unwrap(),
            wanted
        );
        assert_eq!(serde_json::from_str::<Plan>(&plan.text()).unwrap(), plan);
    }

    #[test]
    fn the_schedule_leaves_out_what_is_kept_to_proofs() {
        let plan = Plan::of(&promise(SHOP)).unwrap();
        let names =
            |cadence| -> Vec<&str> { plan.round(cadence).map(|s| s.name.as_str()).collect() };
        assert_eq!(names(false), ["browse", "import", "pay"]);
        assert_eq!(names(true), ["browse", "import"]);
        // Four of five, of one round, is that one.
        assert_eq!((plan.must_pass_of(5), plan.must_pass_of(1)), (4, 1));
    }

    #[test]
    fn a_draft_without_a_pass_rule_runs_once() {
        let plan = Plan::of(&promise("answerWithin: 2s")).unwrap();
        assert_eq!((plan.rounds, plan.must_pass), (1, 1));
        assert!(plan.scenarios.is_empty());
    }

    #[test]
    fn a_job_is_given_longer_than_its_rounds_may_take() {
        let plan = Plan::of(&promise(SHOP)).unwrap();
        // Fifteen requests of 1.3 s, and the address.
        assert_eq!(plan.longest_seconds(5, false), 30);
        assert_eq!(plan.longest_seconds(1, true), 13);
        assert_eq!(plan.job_seconds(1, true), 313);
    }

    #[test]
    fn the_arguments_name_the_address_the_plan_and_the_rounds() {
        assert_eq!(
            arguments("http://checkout.tenir-services-shop.svc", 1, true).join(" "),
            "service-proof --url http://checkout.tenir-services-shop.svc --plan /plan/plan.json --rounds 1 --cadence"
        );
        assert!(!arguments("http://x.svc", 5, false).contains(&"--cadence".to_owned()));
    }
}
