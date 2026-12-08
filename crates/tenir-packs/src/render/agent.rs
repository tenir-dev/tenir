// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The actor template of one version of an agent, as the spec's section 5
//! writes it. It is what the team's session driver creates in Agent
//! Substrate, once for each version that has sessions.
//!
//! Every template has a durable directory. Agent Substrate cannot suspend an
//! actor at `VOLUMES` fidelity that has none: its synchronous suspend fails
//! with `no durable-dir volumes found` and the actor ends `CRASHED` (cluster
//! check C1). An agent that keeps no files gets an empty one, at
//! [`SESSION_DIR`], so a template's volumes and volume mounts depend on
//! `keep.files` alone, and a session can move to any version that keeps the
//! same directories (C8).

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tenir_record::Name;
use tenir_record::agent::{KeptDir, SessionVersion};

/// The durable directory of an agent that keeps no files: empty, and only
/// there so that its sessions can be suspended.
pub const SESSION_DIR: &str = "/var/lib/tenir/session";

/// Where Agent Substrate's trust bundle is mounted in every template, the
/// path `KeptDir` refuses to cover.
pub const TRUST_DIR: &str = "/run/ate/trust";

/// The port an agent serves on: the router sends every request to port 80.
const PORT: u16 = 80;

/// How long the wakeup probe polls, in seconds: the probe is what Agent
/// Substrate's `ResumeActor` waits for, and the router gives up on a resume
/// at 9 s.
const WAKEUP_SECONDS: u32 = 30;

/// The directories a template keeps, in the order the record writes them:
/// the agent's `keep.files`, or [`SESSION_DIR`] when it has none.
pub fn durable_dirs(files: &[KeptDir]) -> Vec<String> {
    if files.is_empty() {
        vec![SESSION_DIR.to_owned()]
    } else {
        files.iter().map(|f| f.as_str().to_owned()).collect()
    }
}

/// An actor template with the name that carries a hash of its content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActorTemplate {
    /// `<agent>-<eight hexadecimal digits of the content's hash>`.
    pub name: String,
    /// The template as Agent Substrate's API takes it, in the proto's JSON
    /// form, with `metadata.name` set.
    pub body: Value,
}

/// The template of `version` of `agent`, in the atespace of `team`.
pub fn actor_template(team: &Name, agent: &Name, version: &SessionVersion) -> ActorTemplate {
    let dirs = durable_dirs(&version.files);
    let mut volumes: Vec<Value> = Vec::new();
    let mut mounts: Vec<Value> = Vec::new();
    for (n, dir) in dirs.iter().enumerate() {
        volumes.push(json!({ "name": format!("keep-{n}"), "durableDir": {} }));
        mounts.push(json!({ "name": format!("keep-{n}"), "mountPath": dir }));
    }
    volumes.push(json!({
        "name": "trust",
        "systemInfo": { "dataSources": [{ "trustBundle": {
            "names": ["egress-mitm.ate.dev", "system-roots.ate.dev"],
            "path": "bundle.pem",
        } }] },
    }));
    mounts.push(json!({ "name": "trust", "mountPath": TRUST_DIR }));
    let mut probe = json!({ "httpGet": {}, "timeoutSeconds": WAKEUP_SECONDS });
    if let Some(path) = &version.ready {
        probe["httpGet"]["path"] = json!(path.as_str());
    }
    let mut body = json!({
        "metadata": { "atespace": team.as_str() },
        "containers": [{
            "name": "agent",
            "image": version.image.as_str(),
            "env": [
                { "name": "PORT", "value": PORT.to_string() },
                { "name": "SSL_CERT_FILE", "value": format!("{TRUST_DIR}/bundle.pem") },
            ],
            "wakeupProbe": probe,
            "volumeMounts": mounts,
        }],
        "volumes": volumes,
        "snapshotConfig": {
            "preferredFidelity": "SNAPSHOT_FIDELITY_VOLUMES",
            "goldenSnapshotConfig": { "mode": "GOLDEN_SNAPSHOT_MODE_DISABLED" },
        },
        "resources": { "limits": {
            "cpuMillicores": u64::try_from(version.cpu.millis()).unwrap_or(u64::MAX),
            "memoryBytes": u64::try_from(version.memory.millis() / 1000).unwrap_or(u64::MAX),
        } },
    });
    let hash: String = Sha256::digest(body.to_string().as_bytes())
        .iter()
        .take(4)
        .map(|b| format!("{b:02x}"))
        .collect();
    let name = format!("{agent}-{hash}");
    body["metadata"]["name"] = json!(name);
    ActorTemplate { name, body }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tenir_record::agent::UrlPath;
    use tenir_record::values::{ImageRef, Quantity};

    fn version(files: &[&str], image: &str, cpu: &str) -> SessionVersion {
        SessionVersion {
            name: Name::new("v1").unwrap(),
            image: ImageRef::parse(&format!(
                "registry.example/agents/release-helper@sha256:{}",
                image.repeat(64)
            ))
            .unwrap(),
            ready: Some(UrlPath::parse("/healthz").unwrap()),
            cpu: Quantity::parse(cpu).unwrap(),
            memory: Quantity::parse("2Gi").unwrap(),
            files: files.iter().map(|f| KeptDir::parse(f).unwrap()).collect(),
        }
    }

    fn made(v: &SessionVersion) -> ActorTemplate {
        actor_template(
            &Name::new("growth").unwrap(),
            &Name::new("release-helper").unwrap(),
            v,
        )
    }

    fn volumes(t: &ActorTemplate) -> (Value, Value) {
        (
            t.body["volumes"].clone(),
            t.body["containers"][0]["volumeMounts"].clone(),
        )
    }

    #[test]
    fn an_agent_that_keeps_no_files_has_an_empty_durable_directory() {
        let t = made(&version(&[], "a", "1"));
        let (volumes, mounts) = volumes(&t);
        assert_eq!(volumes[0], json!({ "name": "keep-0", "durableDir": {} }));
        assert_eq!(
            mounts[0],
            json!({ "name": "keep-0", "mountPath": "/var/lib/tenir/session" }),
            "Agent Substrate cannot suspend a template with none at VOLUMES fidelity"
        );
        assert_eq!(
            volumes.as_array().unwrap().len(),
            2,
            "that one and the trust bundle"
        );
    }

    #[test]
    fn an_agent_that_keeps_files_has_a_directory_for_each_and_no_other() {
        let t = made(&version(&["/data", "/home/agent/notes"], "a", "1"));
        let (volumes, mounts) = volumes(&t);
        assert_eq!(volumes[0], json!({ "name": "keep-0", "durableDir": {} }));
        assert_eq!(volumes[1], json!({ "name": "keep-1", "durableDir": {} }));
        assert_eq!(mounts[0]["mountPath"], "/data");
        assert_eq!(mounts[1]["mountPath"], "/home/agent/notes");
        assert!(
            !t.body.to_string().contains(SESSION_DIR),
            "the default directory is for an agent that keeps nothing"
        );
        assert_eq!(volumes.as_array().unwrap().len(), 3);
    }

    #[test]
    fn every_template_mounts_the_trust_bundle_at_one_path() {
        for files in [&[][..], &["/data"][..]] {
            let t = made(&version(files, "a", "1"));
            let (volumes, mounts) = volumes(&t);
            let last = volumes.as_array().unwrap().last().unwrap().clone();
            assert_eq!(last["name"], "trust");
            assert_eq!(
                last["systemInfo"]["dataSources"][0]["trustBundle"]["names"],
                json!(["egress-mitm.ate.dev", "system-roots.ate.dev"])
            );
            assert_eq!(
                mounts.as_array().unwrap().last().unwrap()["mountPath"],
                "/run/ate/trust"
            );
            let env = &t.body["containers"][0]["env"];
            assert_eq!(
                env[1],
                json!({ "name": "SSL_CERT_FILE", "value": "/run/ate/trust/bundle.pem" })
            );
        }
    }

    #[test]
    fn versions_that_keep_the_same_files_have_the_same_volumes_and_mounts() {
        // A session moves to a version with the same volumes and the same
        // volume mounts, paths included, whatever its image and limits are (C8).
        for files in [&[][..], &["/data"][..]] {
            let one = made(&version(files, "a", "1"));
            let other = made(&version(files, "b", "500m"));
            assert_eq!(volumes(&one), volumes(&other));
            assert_ne!(one.name, other.name);
        }
        let kept = made(&version(&["/data"], "a", "1"));
        let none = made(&version(&[], "a", "1"));
        assert_ne!(volumes(&kept), volumes(&none));
    }

    #[test]
    fn the_name_carries_a_hash_of_the_content() {
        let one = made(&version(&["/data"], "a", "1"));
        let again = made(&version(&["/data"], "a", "1"));
        assert_eq!(one, again);
        let (agent, hash) = one.name.rsplit_once('-').unwrap();
        assert_eq!(agent, "release-helper");
        assert_eq!(hash.len(), 8);
        assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(one.body["metadata"]["name"], one.name.as_str());
        assert_eq!(one.body["metadata"]["atespace"], "growth");
        for changed in [
            made(&version(&["/data"], "b", "1")),
            made(&version(&["/data"], "a", "2")),
            made(&version(&["/other"], "a", "1")),
        ] {
            assert_ne!(changed.name, one.name);
        }
    }

    #[test]
    fn the_limits_the_probe_and_the_fidelity_follow_the_version() {
        let t = made(&version(&["/data"], "a", "1"));
        assert_eq!(
            t.body["resources"],
            json!({ "limits": { "cpuMillicores": 1000, "memoryBytes": 2147483648u64 } })
        );
        assert_eq!(
            t.body["containers"][0]["wakeupProbe"],
            json!({ "httpGet": { "path": "/healthz" }, "timeoutSeconds": 30 })
        );
        assert_eq!(
            t.body["snapshotConfig"]["preferredFidelity"],
            "SNAPSHOT_FIDELITY_VOLUMES"
        );
        assert_eq!(
            t.body["snapshotConfig"]["goldenSnapshotConfig"]["mode"],
            "GOLDEN_SNAPSHOT_MODE_DISABLED"
        );
        let mut without = version(&["/data"], "a", "250m");
        without.ready = None;
        let t = made(&without);
        assert_eq!(
            t.body["containers"][0]["wakeupProbe"]["httpGet"],
            json!({}),
            "the probe asks for / when the agent names no path"
        );
        assert_eq!(t.body["resources"]["limits"]["cpuMillicores"], 250);
    }
}
