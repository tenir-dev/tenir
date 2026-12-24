// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What Tenir asks Prometheus: every question is written here, and so is every
//! name that it knows a series or a label by. What Prometheus keeps of them is
//! in `packs/prometheus`.

use std::time::Duration;

use tenir_packs::render::model_door;

/// The router's time to the first token, as a histogram: one count for each
/// answer that ended, an error too.
pub const FIRST: &str = "llm_d_epp_request_ttft_seconds_bucket";
/// Its time for each token after the first: one count for each streamed answer
/// of two tokens or more.
pub const EACH: &str = "llm_d_epp_request_streaming_tpot_seconds_bucket";
/// The calls for which the router chose a pod. The answer comes after that, or
/// never.
pub const BEGUN: &str = "llm_d_epp_request_total";
/// The calls that the router itself answered, with an error. It counts no
/// error of a server here.
pub const REFUSED: &str = "llm_d_epp_request_error_total";
/// The answers of the door by the way a call named its class, and their status.
pub const ANSWERS: &str = "envoy_vhost_route_upstream_rq_xx";
/// The servers' lengths of answers, all classes together.
pub const LENGTHS: &str = "vllm:request_generation_tokens_bucket";

/// The servers' numbers that say why a class waits.
pub const WAITING: &str = "vllm:num_requests_waiting";
pub const RUNNING: &str = "vllm:num_requests_running";
pub const CACHE_USED: &str = "vllm:kv_cache_usage_perc";
pub const PUT_BACK: &str = "vllm:num_preemptions_total";
pub const LOOKED_UP: &str = "vllm:prefix_cache_queries_total";
pub const FOUND: &str = "vllm:prefix_cache_hits_total";
pub const LOOKED_UP_BESIDE: &str = "vllm:external_prefix_cache_queries_total";
pub const FOUND_BESIDE: &str = "vllm:external_prefix_cache_hits_total";

/// Those that go up and down. The rest are counters, which only start again.
pub const LEVELS: &[&str] = &[WAITING, RUNNING, CACHE_USED];

/// Whether Prometheus could read a pod. It writes one for every scrape.
pub const UP: &str = "up";

/// The labels that tell the series of one page apart. What is left of a
/// series' labels says which pod it is of, and who read it.
pub const OF_A_PAGE: &[&str] = &[
    "__name__",
    "le",
    "model_name",
    "target_model_name",
    "fairness_id",
    "priority",
    "streaming",
    "error_code",
    "engine",
    "envoy_route",
    "envoy_virtual_host",
    "envoy_response_code_class",
];

/// What a label has to be.
#[derive(Debug, Clone)]
enum Is {
    /// One of these, to the letter.
    OneOf(Vec<String>),
    /// What a regular expression matches whole.
    Like(String),
    /// What it does not.
    Unlike(String),
}

/// Text as a regular expression that matches it alone.
fn literal(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_ascii_punctuation() && !matches!(c, '-' | '_' | '/' | ':' | '"') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Text between quotes, as PromQL reads it.
fn quoted(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Every sample of `names` whose labels are as `labels` says, from the last
/// `seconds`.
fn samples(names: &[&str], labels: &[(&str, Is)], seconds: u64) -> String {
    let names = Is::OneOf(names.iter().map(|name| (*name).to_owned()).collect());
    let matchers: Vec<String> = std::iter::once(("__name__", &names))
        .chain(labels.iter().map(|(label, is)| (*label, is)))
        .map(|(label, is)| match is {
            Is::OneOf(these) => match these.as_slice() {
                [one] => format!("{label}={}", quoted(one)),
                these => {
                    let these: Vec<String> = these.iter().map(|this| literal(this)).collect();
                    format!("{label}=~{}", quoted(&these.join("|")))
                }
            },
            Is::Like(pattern) => format!("{label}=~{}", quoted(pattern)),
            Is::Unlike(pattern) => format!("{label}!~{}", quoted(pattern)),
        })
        .collect();
    format!("{{{}}}[{seconds}s]", matchers.join(","))
}

/// The pods of the versions' routers.
fn routers(versions: &[&str]) -> String {
    let names: Vec<String> = versions
        .iter()
        .map(|version| literal(&model_door::router_of(version)))
        .collect();
    format!("(?:{})-.+", names.join("|"))
}

fn whole_seconds(back: Duration) -> u64 {
    back.as_millis()
        .div_ceil(1000)
        .try_into()
        .unwrap_or(u64::MAX)
}

/// What the routers of `versions` counted under the model's `names`, and
/// whether they could be read. A Prometheus of the cluster keeps every name
/// that callers sent. The empty one is for `up`, which names no model.
pub fn of_routers(namespace: &str, versions: &[&str], names: &[String], back: Duration) -> String {
    let names = std::iter::once(String::new()).chain(names.iter().cloned());
    samples(
        &[UP, FIRST, EACH, BEGUN, REFUSED],
        &[
            ("namespace", Is::OneOf(vec![namespace.to_owned()])),
            ("version", one_of(versions)),
            ("pod", Is::Like(routers(versions))),
            ("model_name", Is::OneOf(names.collect())),
        ],
        whole_seconds(back),
    )
}

/// What the door answered to the callers of `model`, `<team>/<model>`. What it
/// answered to a proof is under another name.
pub fn of_the_door(model: &str, back: Duration) -> String {
    samples(
        &[UP, ANSWERS],
        &[
            ("namespace", one_of(&[model_door::NAMESPACE])),
            ("pod", Is::Like(format!("{}-.+", model_door::DEPLOYMENT))),
            // The empty one is for `up`.
            ("envoy_route", Is::Like(format!("|{}/.+", literal(model)))),
        ],
        whole_seconds(back),
    )
}

/// `names` of the servers of `versions`, and whether they could be read. The
/// router of a version has its label `version` too.
pub fn of_servers(namespace: &str, versions: &[&str], names: &[&str], back: Duration) -> String {
    let names: Vec<&str> = std::iter::once(UP).chain(names.iter().copied()).collect();
    samples(
        &names,
        &[
            ("namespace", one_of(&[namespace])),
            ("version", one_of(versions)),
            ("pod", Is::Unlike(routers(versions))),
        ],
        whole_seconds(back),
    )
}

fn one_of(these: &[&str]) -> Is {
    Is::OneOf(these.iter().map(|this| (*this).to_owned()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_question_as_it_is_asked() {
        let hour = Duration::from_secs(3_900);
        let names = [
            "support-assistant".to_owned(),
            "publishers/tenir-models-support/models/support-assistant".to_owned(),
        ];
        let one = ["assistant-5e4673b0"];
        let asked = [
            of_routers("tenir-models-support", &one, &names, hour),
            of_routers(
                "tenir-models-support",
                &["assistant-5e4673b0", "assistant-9c925d64"],
                &names[..1],
                hour,
            ),
            of_the_door("support/assistant", hour),
            of_servers("tenir-models-support", &one, &[LENGTHS], hour),
        ];
        insta::assert_snapshot!(asked.join("\n"));
    }

    /// A name in a question is that name and nothing more, whatever is in it.
    #[test]
    fn a_name_cannot_end_its_quotes() {
        let odd = r#"a"b\c.d|e"#;
        let one = samples(&[UP], &[("model_name", one_of(&[odd]))], 60);
        assert_eq!(one, r#"{__name__="up",model_name="a\"b\\c.d|e"}[60s]"#);
        let two = samples(&[UP], &[("model_name", one_of(&["x", odd]))], 60);
        assert_eq!(
            two,
            r#"{__name__="up",model_name=~"x|a\"b\\\\c\\.d\\|e"}[60s]"#
        );
        let pattern = regex::Regex::new(&format!("^(?:{})$", literal(odd))).unwrap();
        assert!(pattern.is_match(odd));
        assert!(!pattern.is_match(r#"a"b\cxd"#));
    }
}
