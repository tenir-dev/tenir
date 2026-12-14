// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The names the driver reads or writes and the door's configuration both
//! hold, each its own copy: the door's Envoy is rendered by `tenir-packs`,
//! and the driver reads what that Envoy sends. Nothing but this test holds
//! them equal before CI's job `door` runs them together.

use std::collections::BTreeSet;

use serde_json::Value;
use tenir_packs::render::door as render;
use tenir_packs::render::session_driver;
use tenir_record::Name;
use tenir_record::agent::Caller;

use super::super::tls::DOOR_IDENTITY;
use super::super::{
    ANSWER_METADATA, ANSWER_SERVICE_TIME, CANDIDATE, CLAIMS_NAMESPACE, RESERVED, RESTORED_HEADER,
    ROUTE_CONTEXT, SESSION_HEADER, TARGET_HEADER, is_reserved, route_mark,
};
use crate::caller::Issuer;

/// Every object in `value`, itself included, depth first.
fn objects<'a>(value: &'a Value, out: &mut Vec<&'a serde_json::Map<String, Value>>) {
    match value {
        Value::Object(map) => {
            out.push(map);
            map.values().for_each(|v| objects(v, out));
        }
        Value::Array(list) => list.iter().for_each(|v| objects(v, out)),
        _ => {}
    }
}

/// A regular expression of Envoy's (RE2), whole, as the routes match a path.
fn matches(pattern: &str, text: &str) -> bool {
    regex::Regex::new(&format!("^(?:{pattern})$"))
        .unwrap_or_else(|e| panic!("{pattern}: {e}"))
        .is_match(text)
}

#[test]
fn the_names_the_driver_reads_and_writes_are_the_ones_the_door_renders() {
    let agent = render::Agent {
        team: Name::new("growth").unwrap(),
        name: Name::new("notes").unwrap(),
        answer_seconds: 60,
        callers: vec![Caller::parse("pod:support/helpdesk").unwrap()],
        at_once: 4,
        sessions_max: 100,
    };
    let config = render::config(&[agent], "ate-system", render::DEFAULT_ISSUER);
    let files: Vec<Value> = ["lds.yaml", "rds.yaml", "cds.yaml"]
        .iter()
        .map(|name| {
            serde_saphyr::from_str(&config.files[*name]).unwrap_or_else(|e| panic!("{name}: {e}"))
        })
        .collect();
    let mut all = Vec::new();
    files.iter().for_each(|f| objects(f, &mut all));

    // The claims: the JWT filter writes each issuer's under its own key, in
    // the namespace the authorisation filter sends the driver.
    let jwt = all
        .iter()
        .find(|o| o.get("name").and_then(Value::as_str) == Some(CLAIMS_NAMESPACE))
        .expect("a filter whose metadata namespace is the driver's CLAIMS_NAMESPACE");
    let rendered: BTreeSet<&str> = jwt["typed_config"]["providers"]
        .as_object()
        .unwrap()
        .values()
        .map(|p| p["payload_in_metadata"].as_str().unwrap())
        .collect();
    let read: BTreeSet<&str> = [Issuer::ApiServer.key(), Issuer::Substrate.key()].into();
    assert_eq!(rendered, read, "the claims' keys");
    let authz: Vec<_> = all
        .iter()
        .filter(|o| o.contains_key("metadata_context_namespaces"))
        .collect();
    assert!(!authz.is_empty(), "no authorisation filter");
    for filter in &authz {
        assert_eq!(
            filter["metadata_context_namespaces"],
            serde_json::json!([CLAIMS_NAMESPACE])
        );
        // The one request header the driver's answer may set.
        let allowed = filter["decoder_header_mutation_rules"]["allow_expression"]["regex"]
            .as_str()
            .unwrap();
        assert!(matches(allowed, TARGET_HEADER), "{allowed}");
        assert!(!matches(allowed, SESSION_HEADER), "{allowed}");
    }

    // The route's mark, under the context's key: `<team>/<agent>`, and
    // `<team>/<agent>/_candidate`.
    let marks: BTreeSet<String> = all
        .iter()
        .filter_map(|o| o.get("context_extensions"))
        .map(|c| {
            let c = c.as_object().unwrap();
            assert_eq!(c.keys().collect::<Vec<_>>(), [ROUTE_CONTEXT], "{c:?}");
            c[ROUTE_CONTEXT].as_str().unwrap().to_owned()
        })
        .collect();
    // Each mark, read by the driver's own reader, names the agent's team,
    // the agent, and which of its routes.
    let read: BTreeSet<(&str, &str, bool)> = marks
        .iter()
        .map(|m| route_mark(m).unwrap_or_else(|| panic!("the driver reads no route in {m:?}")))
        .collect();
    assert_eq!(
        read,
        BTreeSet::from([("growth", "notes", false), ("growth", "notes", true)])
    );

    // The paths, as the agent's routes take them in their order: the
    // driver's own calls under `_tenir`, in each spelling the driver takes
    // for one, reach a route the door answers itself, and a candidate
    // session's path reaches the candidate route, whose mark is the one the
    // driver reads.
    let routes: Vec<_> = all
        .iter()
        .filter(|o| {
            o.get("match").is_some()
                && o.get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|n| n.starts_with("growth/notes"))
        })
        .collect();
    let first = |path: &str| {
        routes
            .iter()
            .find(|r| match &r["match"] {
                m if m.get("prefix").is_some() => path.starts_with(m["prefix"].as_str().unwrap()),
                m => matches(m["safe_regex"]["regex"].as_str().unwrap(), path),
            })
            .unwrap_or_else(|| panic!("no route of growth/notes takes {path}"))
    };
    for path in [
        format!("/growth/notes/{RESERVED}/session"),
        "/growth/notes/_TENIR/session".to_owned(),
        "/growth/notes/%5Ftenir/session".to_owned(),
        format!("/growth/notes/{CANDIDATE}/v2/{RESERVED}/session"),
    ] {
        let segment = path.rsplit('/').nth(1).unwrap();
        assert!(is_reserved(segment), "{segment}");
        let route = first(&path);
        assert!(
            route.contains_key("direct_response"),
            "{path} is passed on: {route:?}"
        );
    }
    let route = first(&format!("/growth/notes/{CANDIDATE}/v2/x"));
    assert!(route.contains_key("route"), "{route:?}");
    assert_eq!(
        route["name"].as_str(),
        Some(format!("growth/notes/{CANDIDATE}").as_str())
    );

    // The access log names the session's header and the target, the
    // driver's own.
    let logged: Vec<_> = all
        .iter()
        .filter_map(|o| o.get("additional_request_headers_to_log"))
        .collect();
    assert!(!logged.is_empty(), "no access log");
    for headers in logged {
        assert_eq!(*headers, serde_json::json!([SESSION_HEADER, TARGET_HEADER]));
    }

    // What the door notes of the router's answer, in the namespace the
    // driver reads it from; and the agent's restored header, which the door
    // drops so that the driver's alone reaches the caller.
    let noted: Vec<_> = all
        .iter()
        .filter(|o| o.get("metadata_namespace").and_then(Value::as_str) == Some(ANSWER_METADATA))
        .collect();
    assert!(!noted.is_empty(), "no metadata under {ANSWER_METADATA}");
    for rule in noted {
        assert_eq!(
            rule.get("key").and_then(Value::as_str),
            Some(ANSWER_SERVICE_TIME),
            "{rule:?}"
        );
    }
    assert!(
        all.iter()
            .any(|o| o.get("remove").and_then(Value::as_str) == Some(RESTORED_HEADER)),
        "the door does not drop the agent's {RESTORED_HEADER}"
    );

    // The door's identity, which the driver's port admits alone: what the
    // driver is told, and the pod certificate's name the door's own
    // Deployment gets, from its namespace and its service account.
    let args = session_driver::args("ate-system", "ate-system");
    let at = args.iter().position(|a| a == "--door-identity").unwrap();
    assert_eq!(args[at + 1], DOOR_IDENTITY);
    let template = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../packs/door/templates/door.yaml"),
    )
    .unwrap();
    let deployment = template
        .split("\n---\n")
        .find(|doc| doc.contains("\nkind: Deployment\n"))
        .expect("the door's Deployment");
    let field = |pattern: &str| {
        regex::Regex::new(pattern)
            .unwrap()
            .captures(deployment)
            .unwrap_or_else(|| panic!("{pattern} in the door's Deployment"))[1]
            .to_owned()
    };
    let namespace = field(r"(?m)^  namespace: (\S+)$");
    let account = field(r"(?m)^ +serviceAccountName: (\S+)$");
    assert_eq!(
        format!("spiffe://cluster.local/ns/{namespace}/sa/{account}"),
        DOOR_IDENTITY
    );
}
