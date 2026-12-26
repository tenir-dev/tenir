// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The first build of an empty cluster: one change that carries every install
//! step of every component. It opens only where nothing has been built yet,
//! which the gate reads in the base revision alone, since the record is all
//! it reads and what Argo CD applies.

use tenir_record::Platform;

/// The packs whose objects `tenir install` applies before the record holds
/// anything. A platform of these alone, as they were installed, is empty.
pub const BOOTSTRAP: &[&str] = &["argo-cd", "tenir"];

/// Whether a cluster's platform, as one revision holds it, is empty: there is
/// no platform file, or the one there holds only components of the packs
/// `argo-cd` and `tenir`, none under a change, with no build under way and
/// no task, agent, model or service placed. A cluster whose platform was removed down
/// to those counts too: nothing runs on it.
pub fn empty(platform: Option<&Platform>) -> bool {
    platform.is_none_or(|p| {
        p.build.is_none()
            && p.workloads.is_empty()
            && p.agents.is_empty()
            && p.models.is_empty()
            && p.services.is_empty()
            && p.components
                .iter()
                .all(|c| BOOTSTRAP.contains(&c.pack.as_str()) && c.change.is_none())
    })
}

#[cfg(test)]
mod tests {
    use tenir_record::from_yaml;

    use super::*;

    fn platform(components: &str, rest: &str) -> Platform {
        let components = if components.is_empty() {
            String::new()
        } else {
            format!("components:\n{components}")
        };
        from_yaml(&format!(
            "kind: Platform\nversion: v1alpha1\ncluster: lab\nrelease: 0.1.0\n{components}{rest}"
        ))
        .expect("a valid platform")
    }

    const ARGO_CD: &str = "  - { name: argo-cd, pack: argo-cd, version: v3.6.1, reason: The cluster has no GitOps engine. }\n";
    const TENIR: &str = "  - { name: tenir, pack: tenir, version: v0.1.0, reason: Ops set the keeper up to carry it. }\n";
    const SUBSTRATE: &str = "  - { name: agent-substrate, pack: agent-substrate, version: v1.0.0, reason: Tasks run in sandboxes. }\n";

    #[test]
    fn empty_is_nothing_but_what_tenir_install_applied() {
        assert!(empty(None));
        assert!(empty(Some(&platform("", ""))));
        assert!(empty(Some(&platform(&format!("{ARGO_CD}{TENIR}"), ""))));
        assert!(!empty(Some(&platform(
            &format!("{ARGO_CD}{SUBSTRATE}"),
            ""
        ))));
        let under_way = format!(
            "{ARGO_CD}  - {{ name: tenir, pack: tenir, version: v0.1.0, reason: r, change: {{ phase: upgrade, target: v0.2.0, step: image, entry: 20261201t090000-upgrade-tenir }} }}\n"
        );
        assert!(!empty(Some(&platform(&under_way, ""))));
        let building =
            "build: { entry: build-lab-0-1-0, from: 06da3b73fc9aacf144a061f1c9beb110949f1814 }\n";
        assert!(!empty(Some(&platform(ARGO_CD, building))));
        let agent = "agents:\n  - workload: growth/helper\n    image: ghcr.io/acme/helper@sha256:9f8e7d6c5b4a39281706f5e4d3c2b1a09f8e7d6c5b4a39281706f5e4d3c2b1a0\n    serve: { per: session, ready: /healthz, callers: [pod:helpdesk/web] }\n    allocation: { cpu: 500m, memory: 1Gi, atOnce: 10 }\n    placedAt: 2026-12-10T09:00:00Z\n";
        assert!(!empty(Some(&platform(&format!("{ARGO_CD}{TENIR}"), agent))));
    }
}
