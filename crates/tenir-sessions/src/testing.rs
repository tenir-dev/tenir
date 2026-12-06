// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the tests of this crate share: agents' documents and versions.

use tenir_record::agent::{KeptDir, SessionVersion, UrlPath};
use tenir_record::values::{ImageRef, Quantity};
use tenir_record::{Name, from_yaml};

use crate::config::AgentConfig;

/// The egress rules that most of the documents carry.
pub(crate) const EGRESS: &str = r#"egress:
  - https: { hostnames: [api.openai.com], effects: { replaceHeaders: [{ header: Authorization, prefix: "Bearer ", credentialUri: "ate-secret://k8s.io/default/creds/key" }] } }
  - tlsPassthrough: { hostnames: [api.github.com], ports: { numbers: [443] } }
"#;

/// The image of a version: its digest repeats the digit of its name.
fn image(name: &str) -> String {
    let digit = name.chars().find(char::is_ascii_digit).unwrap_or('1');
    format!(
        "registry.example/agents/notes@sha256:{}",
        digit.to_string().repeat(64)
    )
}

/// A version that keeps `files`, 1 CPU and 2 GiB.
pub(crate) fn version(name: &str, files: &[&str]) -> SessionVersion {
    SessionVersion {
        name: Name::new(name).unwrap(),
        image: ImageRef::parse(&image(name)).unwrap(),
        ready: Some(UrlPath::parse("/healthz").unwrap()),
        cpu: Quantity::parse("1").unwrap(),
        memory: Quantity::parse("2Gi").unwrap(),
        files: files.iter().map(|f| KeptDir::parse(f).unwrap()).collect(),
    }
}

/// An agent's document with one version, `v1`, that keeps `/data`, and
/// `extra` after it.
pub(crate) fn agent_yaml(agent: &str, extra: &str) -> String {
    document(agent, &[("v1", &["/data"])], "v1", 200, extra)
}

fn document(
    agent: &str,
    versions: &[(&str, &[&str])],
    new_sessions: &str,
    max: u32,
    extra: &str,
) -> String {
    let versions: String = versions
        .iter()
        .map(|(name, files)| {
            let files = files.join(", ");
            format!(
                "    - {{ name: {name}, image: \"{}\", ready: /healthz, cpu: \"1\", memory: 2Gi, files: [{files}] }}\n",
                image(name)
            )
        })
        .collect();
    format!(
        "agent: {agent}\nsettings:\n  per: session\n  callers: [support/nightly-triage]\n  resumeWithin: 5s\n  answerWithin: 2m\n  suspendAfter: 10m\n  sessions: {{ max: {max}, expireAfter: 7d }}\n  atOnce: 20\n  saveEvery: 1h\n  versions:\n{versions}  newSessions: {new_sessions}\n{extra}"
    )
}

/// An agent with `versions` (name and kept directories), of which
/// `new_sessions` is the one that new sessions get, at most `max` sessions,
/// and the default egress rules.
pub(crate) fn config(
    agent: &str,
    versions: &[(&str, &[&str])],
    new_sessions: &str,
    max: u32,
) -> AgentConfig {
    from_yaml(&document(agent, versions, new_sessions, max, EGRESS)).unwrap()
}
