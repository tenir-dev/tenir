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
/// Those of them that the router still has: it takes one off when its answer
/// ends, breaks off or is left.
pub const IN_FLIGHT: &str = "llm_d_epp_request_running";
/// The calls that the router itself answered, with an error. It counts no
/// error of a server here.
pub const REFUSED: &str = "llm_d_epp_request_error_total";
/// The answers of the door by the way a call named its class, and their status.
pub const ANSWERS: &str = "envoy_vhost_route_upstream_rq_xx";
/// The answers of the pods of each version, whatever class or model a call
/// named, and those that the door gave when it found no pod.
pub const ANSWERED: &str = "envoy_cluster_upstream_rq_xx";
/// The calls that the door sent to a pod without a router's word, since the
/// router did not answer: Envoy v1.38.9 adds one for each. It is of all models
/// together.
pub const PAST: &str = "envoy_http_ext_proc_failure_mode_allowed";
/// Every answer of a listener of the door's pods by its status, with those
/// that the door gave itself and those by which a router refused a call. No
/// route counts either.
pub const ALL_ANSWERS: &str = "envoy_http_downstream_rq_xx";
/// The connections to a version's pods that the pod closed under a call.
///
/// Envoy v1.38.9 adds one when a connection to a pod ends from the other side,
/// a reset too, with an answer on it that is not whole. HTTP/1.1 has one
/// call on a connection, so it is one for each answer that a server cut. It
/// adds one as well for a call that it then sends to another pod, and none
/// when it closes the connection itself, such as for a caller who left. So
/// it is the most there can be, and no more is known from it.
pub const CUT: &str = "envoy_cluster_upstream_cx_destroy_remote_with_active_rq";
/// The servers' lengths of answers, all classes together.
pub const LENGTHS: &str = "vllm:request_generation_tokens_bucket";

/// The answers by the reason that they ended for. vLLM v0.26.0 counts one as
/// `error` that failed after its status was sent, and none that its caller
/// left.
pub const FAILED: &str = "vllm:request_success_total";

/// The lengths of the prompts that a server answered, all classes together, in
/// tokens: one count for each call that ended, and the sum of them.
pub const PROMPTS: &str = "vllm:request_prompt_tokens_bucket";
pub const PROMPTS_SUM: &str = "vllm:request_prompt_tokens_sum";
/// The sum of the lengths of [`LENGTHS`].
pub const LENGTHS_SUM: &str = "vllm:request_generation_tokens_sum";
/// How many tokens of the prompts a server looked for in its cache, how many
/// it found there, and how many of the rest in the tier beside it.
pub const LOOKED_UP: &str = "vllm:prefix_cache_queries_total";
pub const FOUND: &str = "vllm:prefix_cache_hits_total";
pub const FOUND_BESIDE: &str = "vllm:external_prefix_cache_hits_total";
/// How large the calls are for which the router chose a pod, in bytes. Its own
/// count of their tokens is wrong for a streamed answer.
pub const SIZES: &str = "llm_d_epp_request_size_bytes_bucket";
pub const SIZES_SUM: &str = "llm_d_epp_request_size_bytes_sum";

/// Those that go up and down. The rest are counters, which only start again.
pub const LEVELS: &[&str] = &[IN_FLIGHT];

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
    "finished_reason",
    "envoy_route",
    "envoy_virtual_host",
    "envoy_response_code_class",
    "envoy_cluster_name",
    "envoy_http_conn_manager_prefix",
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
    format!("{}[{seconds}s]", these(names, labels))
}

/// Every series of `names` whose labels are as `labels` says.
fn these(names: &[&str], labels: &[(&str, Is)]) -> String {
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
    format!("{{{}}}", matchers.join(","))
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
        &[UP, FIRST, EACH, BEGUN, IN_FLIGHT, REFUSED],
        &[
            ("namespace", Is::OneOf(vec![namespace.to_owned()])),
            ("version", one_of(versions)),
            ("pod", Is::Like(routers(versions))),
            ("model_name", Is::OneOf(names.collect())),
        ],
        whole_seconds(back),
    )
}

/// What the door answered, all its models together, and what it says of the
/// pods of `versions`. What it answered to a proof is under a name of its own.
pub fn of_the_door(team: &str, versions: &[&str], back: Duration) -> String {
    let pods = versions
        .iter()
        .map(|version| model_door::pods_cluster_of(team, version));
    samples(
        &[UP, ANSWERS, ANSWERED, ALL_ANSWERS, CUT, PAST],
        &[
            ("namespace", one_of(&[model_door::NAMESPACE])),
            ("pod", Is::Like(format!("{}-.+", model_door::DEPLOYMENT))),
            // Each of the three is empty for a series that has no such label.
            (
                "envoy_cluster_name",
                Is::OneOf(std::iter::once(String::new()).chain(pods).collect()),
            ),
            (
                "envoy_http_conn_manager_prefix",
                one_of(&["", model_door::LISTENER]),
            ),
            ("envoy_response_code_class", one_of(&["", "2", "4", "5"])),
        ],
        whole_seconds(back),
    )
}

/// What the door says of the calls to `<team>/<model>`, once a minute: the
/// answers by the routes that count them, all that the door answered, and
/// whether its pods could be read.
///
/// The series without a name is [`ANSWERS`] of all models together. A day of
/// each of their series would be too much.
pub fn of_a_model(model: &str, back: Duration) -> String {
    let routes = ["named", "none", "unknown"].map(|class| format!("{model}/{class}"));
    let routes = std::iter::once(String::new()).chain(routes).collect();
    let door = || {
        [
            ("namespace", one_of(&[model_door::NAMESPACE])),
            ("pod", Is::Like(format!("{}-.+", model_door::DEPLOYMENT))),
        ]
    };
    let mut of_it = door().to_vec();
    of_it.extend([
        ("envoy_route", Is::OneOf(routes)),
        (
            "envoy_http_conn_manager_prefix",
            one_of(&["", model_door::LISTENER]),
        ),
    ]);
    format!(
        "({} or sum without (envoy_route) ({}))[{}s:60s]",
        these(&[UP, ANSWERS, ALL_ANSWERS], &of_it),
        these(&[ANSWERS], &door()),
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
            // Of the answers by their end, those that failed.
            ("finished_reason", one_of(&["", "error"])),
        ],
        whole_seconds(back),
    )
}

/// The lengths that the servers of `versions` counted, once a minute, and what
/// they found in their caches. It names nobody who called.
pub fn of_lengths(namespace: &str, versions: &[&str], back: Duration) -> String {
    let names = [
        UP,
        PROMPTS,
        PROMPTS_SUM,
        LENGTHS,
        LENGTHS_SUM,
        LOOKED_UP,
        FOUND,
        FOUND_BESIDE,
    ];
    let servers = [
        ("namespace", one_of(&[namespace])),
        ("version", one_of(versions)),
        ("pod", Is::Unlike(routers(versions))),
    ];
    format!("{}[{}s:60s]", these(&names, &servers), whole_seconds(back))
}

/// How large the calls of each class were that came to the routers of
/// `versions` under the model's `names`, once a minute.
///
/// The series have no name: one with `le` is of [`SIZES`], and one without it of
/// [`SIZES_SUM`]. A router has them for each caller, which nobody asks for here.
pub fn of_sizes(namespace: &str, versions: &[&str], names: &[String], back: Duration) -> String {
    let routers = || {
        vec![
            ("namespace", one_of(&[namespace])),
            ("version", one_of(versions)),
            ("pod", Is::Like(routers(versions))),
        ]
    };
    let mut of_it = routers();
    of_it.push(("model_name", Is::OneOf(names.to_vec())));
    format!(
        "({} or sum without (model_name, target_model_name, fairness_id) ({}))[{}s:60s]",
        these(&[UP], &routers()),
        these(&[SIZES, SIZES_SUM], &of_it),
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
            of_the_door("support", &one, hour),
            of_servers("tenir-models-support", &one, &[LENGTHS, FAILED], hour),
            of_a_model("support/assistant", hour),
            of_lengths("tenir-models-support", &one, hour),
            of_sizes("tenir-models-support", &one, &names, hour),
        ];
        insta::assert_snapshot!(asked.join("\n"));
    }

    /// Who keeps a Prometheus of their own reads there what it has to keep.
    #[test]
    fn the_docs_name_every_number_that_a_judgment_needs() {
        let docs = include_str!("../../../../../docs/reference/packs.md");
        let kept = docs.split("- **Keep these numbers.**").nth(1).unwrap();
        let kept = kept.split("- **Keep the labels**").next().unwrap();
        for name in [
            FIRST,
            EACH,
            BEGUN,
            IN_FLIGHT,
            REFUSED,
            LENGTHS,
            FAILED,
            ANSWERS,
            ANSWERED,
            ALL_ANSWERS,
            CUT,
            PAST,
            UP,
        ] {
            assert!(kept.contains(&format!("`{name}`")), "{name}");
        }
    }

    /// The same for the numbers by which a shape is held to what callers send.
    #[test]
    fn the_docs_name_every_number_that_a_shape_is_read_from() {
        let docs = include_str!("../../../../../docs/reference/packs.md");
        let kept = docs.split("- **Keep these too**").nth(1).unwrap();
        let kept = kept.split("- **Keep the labels**").next().unwrap();
        for name in [
            PROMPTS,
            PROMPTS_SUM,
            LENGTHS_SUM,
            LOOKED_UP,
            FOUND,
            FOUND_BESIDE,
            SIZES,
            SIZES_SUM,
        ] {
            assert!(kept.contains(&format!("`{name}`")), "{name}");
        }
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
