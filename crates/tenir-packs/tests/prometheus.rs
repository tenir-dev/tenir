// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The pack `prometheus`: what it scrapes, what it keeps, what it may read and
//! who reaches it, with and without models and their door.

use std::collections::{BTreeMap, BTreeSet};

use regex::Regex;
use serde_json::{Value, json};
use tenir_packs::Index;
use tenir_packs::render::{ArgoCd, Generated, render};
use tenir_record::values::ImageRef;
use tenir_record::{Name, Snapshot};

const ROOT: &str = "platform/lab/serving/prometheus/";

/// Three models of two teams.
const MODELS: &str = r#"models:
  - team: support
    name: assistant
    servedName: support-assistant
    callers: ["pod:helpdesk/portal"]
    volumeSize: 192Gi
    classes:
      - { name: chat, slo: { ttft: 1s, tpot: 50ms, goodput: 99% } }
    versions:
      - id: 5e4673b0
        source: hf://Qwen/Qwen3-8B:9c925d64d72725edaf899c6cb9c377fd0709d9c5
        gpu: { type: nvidia-h100-80gb, count: 1 }
        maxModelLen: 131072
        router: blind
        replicas: 1
        weight: 100
        phase: serving
  - team: support
    name: triage
    servedName: triage
    callers: ["pod:helpdesk/portal"]
    volumeSize: 192Gi
    classes:
      - { name: chat, slo: { ttft: 1s, tpot: 50ms, goodput: 99% } }
    versions:
      - id: 5e4673b0
        source: hf://Qwen/Qwen3-8B:9c925d64d72725edaf899c6cb9c377fd0709d9c5
        gpu: { type: nvidia-h100-80gb, count: 1 }
        maxModelLen: 131072
        router: blind
        replicas: 1
        weight: 100
        phase: serving
  - team: growth
    name: writer
    servedName: writer
    callers: ["pod:growth-apps/mail"]
    volumeSize: 192Gi
    classes:
      - { name: mail, slo: { ttft: 5s, tpot: 80ms, goodput: 95% } }
    versions:
      - id: 5e4673b0
        source: hf://Qwen/Qwen3-8B:9c925d64d72725edaf899c6cb9c377fd0709d9c5
        gpu: { type: nvidia-h100-80gb, count: 1 }
        maxModelLen: 131072
        router: blind
        replicas: 1
        weight: 100
        phase: serving
"#;

/// The models' charter, which gives a second team a GPU and names no
/// Prometheus of the cluster's: what the door's models are made from.
fn charter() -> String {
    include_str!("../../../fixtures/packs/models/charter/lab.yaml")
        .replace(
            "  draft: {",
            "  growth: { cpu: \"4\", memory: 8Gi, atOnce: 1, gpus: { nvidia-h100-80gb: 1 } }\n  draft: {",
        )
        .replace(
            "mustReuse: { prometheus: http://prometheus.monitoring.svc:9090 }\n",
            "",
        )
        .replace("support: [sam]", "support: [sam], growth: [kim]")
}

/// The platform with the pack, `components` beside it and `models`.
fn rendered(components: &str, models: &str) -> Generated {
    with_parameters("", components, models)
}

/// The same, with `more` in the pack's own entry.
fn with_parameters(more: &str, components: &str, models: &str) -> Generated {
    let packs = Index::builtin().expect("the packs load");
    let version = packs.get("prometheus").expect("the pack").pin.version();
    let release = env!("CARGO_PKG_VERSION");
    let platform = format!(
        "kind: Platform\nversion: v1alpha1\ncluster: lab\nrelease: {release}\ncomponents:\n\
         \x20 - {{ name: prometheus, pack: prometheus, version: {version}, reason: Models need it.{more} }}\n\
         {components}{models}"
    );
    let (record, errors) = Snapshot::from_files(BTreeMap::from([
        (
            "platform/lab/platform.yaml".to_owned(),
            platform.into_bytes(),
        ),
        ("charter/lab.yaml".to_owned(), charter().into_bytes()),
    ]));
    let lab = Name::new("lab").unwrap();
    assert!(record.platforms.contains_key(&lab), "{errors:#?}");
    assert!(record.charters.contains_key(&lab), "{errors:#?}");
    render(&record, &lab, &packs, &ArgoCd).unwrap_or_else(|e| panic!("{e:#?}"))
}

/// The components of the models' door.
fn door() -> String {
    let packs = Index::builtin().expect("the packs load");
    ["cert-manager", "model-door"]
        .map(|pack| {
            let version = packs.get(pack).expect("the pack").pin.version();
            format!("  - {{ name: {pack}, pack: {pack}, version: {version}, reason: Models need it. }}\n")
        })
        .concat()
}

/// The pack beside two teams' models and their door.
fn full() -> Generated {
    rendered(&door(), MODELS)
}

fn objects(tree: &Generated) -> Vec<Value> {
    tree.files
        .iter()
        .filter(|(path, _)| path.to_string().starts_with(ROOT))
        .flat_map(|(_, bytes)| {
            serde_saphyr::from_multiple::<Value>(std::str::from_utf8(bytes).unwrap()).unwrap()
        })
        .collect()
}

fn object(tree: &Generated, kind: &str, name: &str) -> Value {
    objects(tree)
        .into_iter()
        .find(|o| o["kind"] == kind && o["metadata"]["name"] == name)
        .unwrap_or_else(|| panic!("no {kind} {name}"))
}

fn config(tree: &Generated) -> Value {
    let map = object(tree, "ConfigMap", "prometheus");
    serde_saphyr::from_str(map["data"]["prometheus.yml"].as_str().unwrap()).unwrap()
}

fn job(config: &Value, name: &str) -> Value {
    config["scrape_configs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|job| job["job_name"] == name)
        .unwrap_or_else(|| panic!("no job {name}"))
        .clone()
}

/// The labels left of `labels` after `rules`, or nothing where one drops
/// them, as Prometheus applies them: a pattern matches a whole value.
fn relabelled(rules: &Value, labels: &[(&str, &str)]) -> Option<BTreeMap<String, String>> {
    let mut labels: BTreeMap<String, String> = labels
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    for rule in rules.as_array().unwrap() {
        let pattern = rule["regex"].as_str().unwrap_or("(.*)");
        let pattern = Regex::new(&format!("^(?s:{pattern})$")).unwrap();
        let source: Vec<&str> = rule["source_labels"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|name| labels.get(name.as_str().unwrap()).map_or("", |v| v))
            .collect();
        let source = source.join(";");
        match rule["action"].as_str().unwrap_or("replace") {
            "keep" => {
                if !pattern.is_match(&source) {
                    return None;
                }
            }
            "labeldrop" => labels.retain(|name, _| !pattern.is_match(name)),
            "labelmap" => {
                let to = rule["replacement"].as_str().unwrap();
                let mapped: Vec<_> = labels
                    .iter()
                    .filter(|(name, _)| pattern.is_match(name))
                    .map(|(name, value)| (pattern.replace(name, to).into_owned(), value.clone()))
                    .collect();
                labels.extend(mapped);
            }
            "replace" => {
                if let Some(found) = pattern.captures(&source) {
                    labels.insert(
                        rule["target_label"].as_str().unwrap().to_owned(),
                        found[1].to_owned(),
                    );
                }
            }
            other => panic!("an action this test does not know: {other}"),
        }
    }
    labels.retain(|name, _| !name.starts_with("__meta_"));
    Some(labels)
}

/// What Prometheus knows of one port of a pod before it scrapes it.
fn pod<'a>(
    namespace: &'a str,
    name: &'a str,
    app: &'a str,
    component: &'a str,
    port: &'a str,
    phase: &'a str,
) -> [(&'a str, &'a str); 6] {
    [
        ("__meta_kubernetes_namespace", namespace),
        ("__meta_kubernetes_pod_name", name),
        ("__meta_kubernetes_pod_label_app_kubernetes_io_name", app),
        ("__meta_kubernetes_pod_label_kserve_io_component", component),
        ("__meta_kubernetes_pod_container_port_number", port),
        ("__meta_kubernetes_pod_phase", phase),
    ]
}

fn labels(of: &[(&str, &str)]) -> Option<BTreeMap<String, String>> {
    Some(
        of.iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
    )
}

#[test]
fn the_pack_with_models_and_their_door() {
    let tree = full();
    let text: String = tree
        .files
        .iter()
        .filter(|(path, _)| path.to_string().starts_with(ROOT))
        .map(|(path, bytes)| {
            format!(
                "=== {path}\n{}\n",
                std::str::from_utf8(bytes).unwrap().trim_end()
            )
        })
        .collect();
    insta::assert_snapshot!("the_numbers_of_models", text);
}

/// Each job names the namespaces of the platform's models and no other. A list
/// that is empty means the whole cluster to Prometheus, so a job without one
/// is not there at all.
#[test]
fn it_looks_for_pods_only_where_models_are() {
    let config = config(&full());
    let teams = json!(["tenir-models-growth", "tenir-models-support"]);
    for (name, namespaces) in [
        ("tenir-routers", &teams),
        ("tenir-servers", &teams),
        ("tenir-door", &json!(["tenir-models"])),
    ] {
        assert_eq!(
            job(&config, name)["kubernetes_sd_configs"],
            json!([{ "role": "pod", "namespaces": { "names": namespaces } }]),
            "{name}"
        );
    }
    assert_eq!(config["scrape_configs"].as_array().unwrap().len(), 3);

    let alone = rendered("", "");
    assert_eq!(self::config(&alone)["scrape_configs"], Value::Null);
    let peers = object(&alone, "NetworkPolicy", "prometheus")["spec"]["egress"].to_string();
    assert!(!peers.contains("tenir-models"), "{peers}");
    let door = rendered(&door(), "");
    let jobs = self::config(&door)["scrape_configs"].clone();
    assert_eq!(jobs.as_array().unwrap().len(), 1);
    assert_eq!(jobs[0]["job_name"], "tenir-door");
}

#[test]
fn it_scrapes_each_routers_and_each_servers_metrics_port() {
    let config = config(&full());
    let router = "assistant-5e4673b0-router";
    let server = "assistant-5e4673b0";
    let space = "tenir-models-support";

    let rules = &job(&config, "tenir-routers")["relabel_configs"];
    let name = "assistant-5e4673b0-router-6c9f7d5b8-x2v9k";
    assert_eq!(
        relabelled(rules, &pod(space, name, router, "", "9090", "Running")),
        labels(&[("namespace", space), ("version", server), ("pod", name)])
    );
    for other in [
        pod(space, name, router, "", "9002", "Running"),
        pod(space, name, router, "", "9090", "Succeeded"),
        pod(space, "a", server, "workload", "9090", "Running"),
        pod(space, "a", "a-router", "", "9090", "Running"),
    ] {
        assert_eq!(relabelled(rules, &other), None, "{other:?}");
    }

    let rules = &job(&config, "tenir-servers")["relabel_configs"];
    let name = "assistant-5e4673b0-kserve-7d9c5f6b4-q8w2z";
    assert_eq!(
        relabelled(
            rules,
            &pod(space, name, server, "workload", "8000", "Running")
        ),
        labels(&[("namespace", space), ("version", server), ("pod", name)])
    );
    for other in [
        pod(space, name, server, "workload", "8000", "Failed"),
        pod(space, name, server, "", "8000", "Running"),
        pod(space, "a", router, "", "9090", "Running"),
    ] {
        assert_eq!(relabelled(rules, &other), None, "{other:?}");
    }

    let rules = &job(&config, "tenir-door")["relabel_configs"];
    assert_eq!(
        relabelled(
            rules,
            &pod("tenir-models", "door-1", "door", "", "8090", "Running")
        ),
        labels(&[("namespace", "tenir-models"), ("pod", "door-1")])
    );
    assert_eq!(
        relabelled(
            rules,
            &pod("tenir-models", "door-1", "door", "", "8443", "Running")
        ),
        None
    );
}

/// The jobs that a Prometheus of the cluster is given to paste find the same
/// pods as Tenir's own do, and write the same labels.
#[test]
fn the_jobs_in_the_docs_find_what_its_own_do() {
    let docs = include_str!("../../../docs/reference/packs.md");
    let jobs: Vec<Value> = docs
        .split("```yaml\n")
        .filter(|block| block.starts_with("- job_name:"))
        .map(|block| {
            let text = block.split("```").next().unwrap();
            serde_saphyr::from_str::<Vec<Value>>(text)
                .unwrap()
                .remove(0)
        })
        .collect();
    let own = config(&full());
    let space = "tenir-models-support";
    let router = "assistant-5e4673b0-router";
    let server = "assistant-5e4673b0";
    let pods = [
        pod(
            space,
            "assistant-5e4673b0-router-6c9f7d5b8-x2v9k",
            router,
            "",
            "9090",
            "Running",
        ),
        pod(
            space,
            "assistant-5e4673b0-router-6c9f7d5b8-x2v9k",
            router,
            "",
            "9002",
            "Running",
        ),
        pod(
            space,
            "assistant-5e4673b0-kserve-7d9c5f6b4-q8w2z",
            server,
            "workload",
            "8000",
            "Running",
        ),
        pod(
            space,
            "assistant-5e4673b0-kserve-7d9c5f6b4-q8w2z",
            server,
            "workload",
            "8000",
            "Failed",
        ),
        pod("tenir-models", "door-1", "door", "", "8090", "Running"),
        pod("tenir-models", "door-1", "door", "", "8443", "Running"),
    ];
    let names: Vec<&str> = jobs
        .iter()
        .map(|j| j["job_name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["tenir-routers", "tenir-servers", "tenir-door"]);
    for theirs in &jobs {
        let name = theirs["job_name"].as_str().unwrap();
        let ours = job(&own, name);
        assert_eq!(theirs["follow_redirects"], false, "{name}");
        for pod in &pods {
            assert_eq!(
                relabelled(&theirs["relabel_configs"], pod),
                relabelled(&ours["relabel_configs"], pod),
                "{name} {pod:?}"
            );
        }
    }
}

/// The class, the version and the pod stay on what is kept, and a call under a
/// name the model does not have counts for nothing.
#[test]
fn it_keeps_what_a_judgment_needs() {
    let config = config(&full());
    let rules = &job(&config, "tenir-routers")["metric_relabel_configs"];
    let series = |metric: &'static str, version: &'static str, model: &'static str| {
        relabelled(
            rules,
            &[
                ("__name__", metric),
                ("namespace", "tenir-models-support"),
                ("version", version),
                ("pod", "a"),
                ("model_name", model),
                ("target_model_name", model),
                ("fairness_id", "default-flow"),
                ("priority", "100"),
                ("streaming", "true"),
                ("le", "1.0"),
            ],
        )
    };
    for metric in [
        "llm_d_epp_request_ttft_seconds_bucket",
        "llm_d_epp_request_ttft_seconds_count",
        "llm_d_epp_request_streaming_tpot_seconds_bucket",
        "llm_d_epp_request_streaming_tpot_seconds_count",
        "llm_d_epp_request_total",
        "llm_d_epp_request_running",
        "llm_d_epp_request_error_total",
    ] {
        assert_eq!(
            series(metric, "assistant-5e4673b0", "support-assistant"),
            labels(&[
                ("__name__", metric),
                ("namespace", "tenir-models-support"),
                ("version", "assistant-5e4673b0"),
                ("pod", "a"),
                ("model_name", "support-assistant"),
                ("priority", "100"),
                ("streaming", "true"),
                ("le", "1.0"),
            ])
        );
    }
    let ttft = "llm_d_epp_request_ttft_seconds_bucket";
    // What the shape of a class is read from.
    for metric in [
        "llm_d_epp_request_size_bytes_bucket",
        "llm_d_epp_request_size_bytes_sum",
        "llm_d_epp_request_size_bytes_count",
    ] {
        assert!(
            series(metric, "assistant-5e4673b0", "support-assistant").is_some(),
            "{metric}"
        );
    }
    // The name that KServe adds, and the one of another team's model.
    let added = "publishers/tenir-models-support/models/support-assistant";
    assert!(series(ttft, "assistant-5e4673b0", added).is_some());
    let other = "publishers/tenir-models-growth/models/support-assistant";
    assert_eq!(series(ttft, "assistant-5e4673b0", other), None);
    // It names no model.
    for metric in [
        "llm_d_epp_prefix_indexer_hit_ratio_sum",
        "llm_d_epp_prefix_indexer_hit_ratio_count",
    ] {
        let of = [
            ("__name__", metric),
            ("namespace", "tenir-models-support"),
            ("version", "assistant-5e4673b0"),
            ("pod", "a"),
            ("plugin_name", "approx-prefix-cache-producer"),
            ("plugin_type", "approx-prefix-cache-producer"),
        ];
        assert_eq!(relabelled(rules, &of), labels(&of));
    }
    assert!(series(ttft, "triage-5e4673b0", "triage").is_some());
    for (metric, version, model) in [
        (ttft, "assistant-5e4673b0", "gpt-4o"),
        (ttft, "assistant-5e4673b0", "other"),
        // Another model's name.
        (ttft, "assistant-5e4673b0", "triage"),
    ] {
        assert_eq!(series(metric, version, model), None, "{metric} {model}");
    }
    // A streamed answer counts once for every piece of it.
    for metric in [
        "llm_d_epp_request_input_tokens_bucket",
        "llm_d_epp_request_output_tokens_count",
        "llm_d_epp_request_cached_tokens_sum",
    ] {
        let kept = series(metric, "assistant-5e4673b0", "support-assistant");
        assert_eq!(kept, None, "{metric}");
    }

    let rules = &job(&config, "tenir-servers")["metric_relabel_configs"];
    let of = [("pod", "a"), ("engine", "0"), ("model_name", "triage")];
    for metric in [
        "vllm:num_requests_running",
        "vllm:num_requests_waiting",
        "vllm:kv_cache_usage_perc",
        "vllm:num_preemptions_total",
        "vllm:request_success_total",
        "vllm:prefix_cache_queries_total",
        "vllm:prefix_cache_hits_total",
        "vllm:external_prefix_cache_queries_total",
        "vllm:external_prefix_cache_hits_total",
        "vllm:request_prompt_tokens_bucket",
        "vllm:request_prompt_tokens_sum",
        "vllm:request_prompt_tokens_count",
        "vllm:request_generation_tokens_bucket",
        "vllm:request_generation_tokens_sum",
        "vllm:request_generation_tokens_count",
    ] {
        let mut series = of.to_vec();
        series.push(("__name__", metric));
        assert_eq!(
            relabelled(rules, &series),
            labels(&[("__name__", metric), ("pod", "a")])
        );
    }
    let mut series = of.to_vec();
    series.push(("__name__", "vllm:time_to_first_token_seconds_bucket"));
    assert_eq!(relabelled(rules, &series), None);

    let rules = &job(&config, "tenir-door")["metric_relabel_configs"];
    let route = [
        ("__name__", "envoy_vhost_route_upstream_rq_xx"),
        ("envoy_virtual_host", "models"),
        ("envoy_route", "support/assistant/named"),
        ("envoy_response_code_class", "5"),
    ];
    assert_eq!(
        relabelled(rules, &route),
        labels(&[route[0], route[2], route[3]])
    );
    for metric in [
        "envoy_cluster_upstream_rq_xx",
        "envoy_cluster_upstream_cx_destroy_remote_with_active_rq",
    ] {
        let cluster = |name| [("__name__", metric), ("envoy_cluster_name", name)];
        let pods = cluster("support/assistant-5e4673b0/pods");
        assert_eq!(relabelled(rules, &pods), labels(&pods));
        let router = cluster("support/assistant-5e4673b0/router");
        assert_eq!(relabelled(rules, &router), None);
    }
    // What the callers' listener answered and sent past a router, and no other.
    for metric in [
        "envoy_http_downstream_rq_xx",
        "envoy_http_ext_proc_failure_mode_allowed",
    ] {
        let listener = |name| {
            [
                ("__name__", metric),
                ("envoy_http_conn_manager_prefix", name),
                ("envoy_response_code_class", "5"),
            ]
        };
        let door = listener("door");
        assert_eq!(relabelled(rules, &door), labels(&door));
        assert_eq!(relabelled(rules, &listener("status")), None);
    }
}

/// One pod that answers with a redirect, with no end or with a million labels
/// takes no other's numbers with it.
#[test]
fn a_pod_cannot_send_it_elsewhere_or_fill_it() {
    let config = config(&full());
    for job in config["scrape_configs"].as_array().unwrap() {
        assert_eq!(job["follow_redirects"], false, "{job}");
        // The most that a model may be is far from both: twenty classes under
        // both of its names, a server that reads ten million tokens, a door
        // before a hundred models of two versions.
        let (page, series) = match job["job_name"].as_str().unwrap() {
            "tenir-routers" => (16, 20 * 2 * (103 + 10)),
            "tenir-servers" => (1, 63),
            "tenir-door" => (16, 100 * 62 + 10),
            other => panic!("a job this test does not know: {other}"),
        };
        let limit = job["body_size_limit"].as_str().unwrap();
        let limit: u64 = limit.strip_suffix("MB").unwrap().parse().unwrap();
        assert!(limit >= page, "{job}");
        assert!(job["sample_limit"].as_u64().unwrap() >= series, "{job}");
    }
    for limit in [
        "label_limit",
        "label_name_length_limit",
        "label_value_length_limit",
    ] {
        assert!(
            config["global"][limit].as_u64().is_some_and(|n| n > 0),
            "{limit}"
        );
    }
}

#[test]
fn it_keeps_fifteen_days_on_the_default_storage_class() {
    let tree = full();
    assert_eq!(
        config(&tree)["storage"]["tsdb"]["retention"],
        json!({ "time": "15d", "size": "8GB" })
    );
    let set = object(&tree, "StatefulSet", "prometheus");
    assert_eq!(set["spec"]["replicas"], 1);
    // Without it, a version that never becomes ready is there for good.
    assert_eq!(set["spec"]["podManagementPolicy"], "Parallel");
    let claim = &set["spec"]["volumeClaimTemplates"][0]["spec"];
    assert_eq!(claim["resources"]["requests"]["storage"], "10Gi");
    assert_eq!(claim.get("storageClassName"), None);

    let packs = Index::builtin().unwrap();
    let requires = serde_json::to_value(&packs.get("prometheus").unwrap().requires).unwrap();
    let class = requires
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["check"] == "defaultStorageClass")
        .expect("preflight says when no class is the default");
    assert_eq!(class["claims"], "10Gi");
}

/// It may list and watch pods, where a RoleBinding says so. The one here is for
/// the door's namespace, and comes with the door.
#[test]
fn it_has_no_right_for_the_whole_cluster() {
    let tree = full();
    assert!(
        objects(&tree)
            .iter()
            .all(|o| o["kind"] != "ClusterRoleBinding")
    );
    assert_eq!(
        object(&tree, "ClusterRole", "tenir-prometheus-models")["rules"],
        json!([{ "apiGroups": [""], "resources": ["pods"], "verbs": ["list", "watch"] }])
    );
    let binding = object(&tree, "RoleBinding", "tenir-prometheus-models");
    assert_eq!(binding["metadata"]["namespace"], "tenir-models");
    assert_eq!(
        binding["subjects"],
        json!([{ "kind": "ServiceAccount", "name": "prometheus", "namespace": "tenir-prometheus" }])
    );
    assert!(
        objects(&rendered("", MODELS))
            .iter()
            .all(|o| o["kind"] != "RoleBinding")
    );
}

#[test]
fn the_keeper_alone_reaches_it() {
    let keeper = |namespace: &str| {
        json!([{
            "from": [{
                "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": namespace } },
                "podSelector": { "matchLabels": { "app.kubernetes.io/name": "tenir-keeper" } },
            }],
            "ports": [{ "protocol": "TCP", "port": 9090 }],
        }])
    };
    let policy = object(&full(), "NetworkPolicy", "prometheus");
    assert_eq!(policy["spec"]["podSelector"], json!({}));
    assert_eq!(policy["spec"]["policyTypes"], json!(["Ingress", "Egress"]));
    assert_eq!(policy["spec"]["ingress"], keeper("tenir-system"));

    let release = env!("CARGO_PKG_VERSION");
    let elsewhere = rendered(
        &format!(
            "  - {{ name: tenir, pack: tenir, version: v{release}, reason: Tenir keeps this cluster., parameters: {{ namespace: platform-ops, recordRepository: \"https://github.com/acme/record.git\" }} }}\n"
        ),
        "",
    );
    let policy = object(&elsewhere, "NetworkPolicy", "prometheus");
    assert_eq!(policy["spec"]["ingress"], keeper("platform-ops"));
}

/// KEDA's operator is let in beside the keeper, and nothing else of KEDA's:
/// Tenir's own once its install has ended, or the cluster's in the namespace that
/// the parameter names.
#[test]
fn what_scales_the_models_reaches_it_once_it_is_there() {
    let version = |pack: &str| {
        let packs = Index::builtin().unwrap();
        packs.get(pack).unwrap().pin.version().to_owned()
    };
    let let_in = |tree: &Generated| {
        let policy = object(tree, "NetworkPolicy", "prometheus");
        let ingress = policy["spec"]["ingress"].as_array().unwrap().clone();
        assert_eq!(
            ingress[0],
            object(&full(), "NetworkPolicy", "prometheus")["spec"]["ingress"][0],
            "the keeper is let in as before"
        );
        ingress[1..].to_vec()
    };
    let operator = |namespace: &str| {
        json!({
            "from": [{
                "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": namespace } },
                "podSelector": { "matchLabels": { "app": "keda-operator" } },
            }],
            "ports": [{ "protocol": "TCP", "port": 9090 }],
        })
    };
    let keda = |change: &str| {
        format!(
            "  - {{ name: keda, pack: keda, version: {}, reason: A model scales.{change} }}\n",
            version("keda")
        )
    };
    let own = rendered(&format!("{}{}", door(), keda("")), MODELS);
    assert_eq!(let_in(&own), [operator("keda")]);
    let coming = keda(&format!(
        ", change: {{ phase: install, step: keda, entry: install-keda-{} }}",
        version("keda").replace('.', "-")
    ));
    let coming = rendered(&format!("{}{coming}", door()), MODELS);
    assert_eq!(let_in(&coming), Vec::<Value>::new());

    let theirs = with_parameters(
        ", parameters: { kedaNamespace: autoscaling }",
        &door(),
        MODELS,
    );
    assert_eq!(let_in(&theirs), [operator("autoscaling")]);
}

/// Out to the servers, the routers and the door's status by namespace, and to
/// no address without one but on the API server's ports.
#[test]
fn it_reaches_the_models_and_the_api_server() {
    let policy = object(&full(), "NetworkPolicy", "prometheus");
    let egress = policy["spec"]["egress"].as_array().unwrap();
    let ports = |rule: &Value| -> BTreeSet<u64> {
        rule["ports"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["port"].as_u64().unwrap())
            .collect()
    };
    assert_eq!(egress.len(), 4);
    assert_eq!(
        egress[0]["to"],
        json!([{ "namespaceSelector": { "matchExpressions": [{
            "key": "kubernetes.io/metadata.name", "operator": "In",
            "values": ["tenir-models-growth", "tenir-models-support"],
        }] } }])
    );
    assert_eq!(ports(&egress[0]), [8000, 9090].into());
    assert_eq!(
        egress[1]["to"],
        json!([{
            "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": "tenir-models" } },
            "podSelector": { "matchLabels": { "app.kubernetes.io/name": "door" } },
        }])
    );
    assert_eq!(ports(&egress[1]), [8090].into());
    assert_eq!(ports(&egress[2]), [53].into());
    let anywhere: Vec<_> = egress.iter().filter(|r| r.get("to").is_none()).collect();
    assert_eq!(anywhere.len(), 1);
    assert_eq!(ports(anywhere[0]), [443, 6443].into());
}

#[test]
fn its_pod_is_restricted_and_its_image_pinned() {
    let tree = full();
    assert_eq!(
        object(&tree, "Namespace", "tenir-prometheus")["metadata"]["labels"]["pod-security.kubernetes.io/enforce"],
        "restricted"
    );
    let set = object(&tree, "StatefulSet", "prometheus");
    let pod = &set["spec"]["template"]["spec"];
    assert_eq!(pod["securityContext"]["runAsNonRoot"], true);
    assert_eq!(
        pod["securityContext"]["seccompProfile"]["type"],
        "RuntimeDefault"
    );
    let containers = pod["containers"].as_array().unwrap();
    assert_eq!(containers.len(), 1);
    assert_eq!(
        containers[0]["securityContext"],
        json!({
            "allowPrivilegeEscalation": false,
            "readOnlyRootFilesystem": true,
            "capabilities": { "drop": ["ALL"] },
        })
    );
    let image = ImageRef::parse(containers[0]["image"].as_str().unwrap()).unwrap();
    assert!(image.digest().is_some());
    let packs = Index::builtin().unwrap();
    let version = packs.get("prometheus").unwrap().pin.version();
    assert!(image.tag().unwrap().starts_with(version));
}

/// Every object reads as its Kubernetes type, with no field lost.
#[test]
fn every_object_is_one_kubernetes_takes() {
    use k8s_openapi::api::apps::v1::StatefulSet;
    use k8s_openapi::api::core::v1::{ConfigMap, Namespace, Service, ServiceAccount};
    use k8s_openapi::api::networking::v1::NetworkPolicy;
    use k8s_openapi::api::rbac::v1::{ClusterRole, RoleBinding};
    fn read<T: serde::de::DeserializeOwned + serde::Serialize>(object: &Value) -> Value {
        serde_json::to_value(serde_json::from_value::<T>(object.clone()).unwrap()).unwrap()
    }
    for object in objects(&full()) {
        let mut read = match object["kind"].as_str().unwrap() {
            "Namespace" => read::<Namespace>(&object),
            "ServiceAccount" => read::<ServiceAccount>(&object),
            "ClusterRole" => read::<ClusterRole>(&object),
            "RoleBinding" => read::<RoleBinding>(&object),
            "ConfigMap" => read::<ConfigMap>(&object),
            "StatefulSet" => read::<StatefulSet>(&object),
            "Service" => read::<Service>(&object),
            "NetworkPolicy" => read::<NetworkPolicy>(&object),
            other => panic!("a kind this test does not know: {other}"),
        };
        // The type writes what a claim is, which a manifest leaves out.
        if let Some(claim) = read.pointer_mut("/spec/volumeClaimTemplates/0") {
            let claim = claim.as_object_mut().unwrap();
            claim.remove("apiVersion");
            claim.remove("kind");
        }
        assert_eq!(read, object);
    }
}

/// The door has the label, the port and the names that this pack looks for.
#[test]
fn the_door_is_where_it_looks() {
    let tree = full();
    let file = |path: &str| {
        let (_, bytes) = tree
            .files
            .iter()
            .find(|(p, _)| p.to_string() == path)
            .unwrap_or_else(|| panic!("no {path}"));
        std::str::from_utf8(bytes).unwrap()
    };
    let door =
        serde_saphyr::from_multiple::<Value>(file("platform/lab/serving/model-door/door.yaml"))
            .unwrap()
            .into_iter()
            .find(|o| o["kind"] == "Deployment")
            .expect("the door's pods");
    let pod = &door["spec"]["template"];
    assert_eq!(pod["metadata"]["labels"]["app.kubernetes.io/name"], "door");
    assert_eq!(door["metadata"]["namespace"], "tenir-models");
    assert!(
        pod["spec"]["containers"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|c| c["ports"].as_array().into_iter().flatten())
            .any(|port| port["containerPort"] == 8090)
    );
    let routes = file("platform/lab/models/door/door-routes.yaml");
    for name in ["support/assistant/named", "support/assistant-5e4673b0/pods"] {
        assert!(routes.contains(name), "{name}");
    }
}
