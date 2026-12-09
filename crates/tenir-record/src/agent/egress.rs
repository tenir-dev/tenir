// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The rules of a session's egress policy, in the names of Agent Substrate's
//! API as JSON, so that the rules of the spec's section 5 are written as they
//! are there. Converting them to Substrate's own types is the session
//! driver's work: this crate does not depend on the API.
//!
//! Unlike the rest of the agent's file, a rule refuses a field it does not
//! know: ignoring an unknown effect would let a session reach more than the
//! record said.

use serde::{Deserialize, Serialize};

use crate::parse::Errors;

/// The shortest and longest an actor token's life may be, in seconds:
/// Substrate mints it for 5 to 60 minutes.
pub const JWT_SECONDS: std::ops::RangeInclusive<i64> = 300..=3600;

/// One egress rule: a protocol, and the hosts it lets through.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub enum EgressRule {
    /// Plain HTTP, which the gateway can put a credential into.
    Http(HostRule),
    /// HTTPS, which the gateway intercepts to put a credential or an actor
    /// token into.
    Https(HostRule),
    /// TLS that the gateway passes through untouched, with no effects.
    TlsPassthrough(HostRule),
}

/// The most host names in one rule: `hostnames` has `+k8s:maxItems=256` in
/// `ateapi.proto`, and `+k8s:listType=set`, so a name may not repeat.
pub const HOSTNAMES_MAX: usize = 256;

/// The names a sandbox looks a host up by. Its resolver tries a Service's
/// short name with the cluster's search domains first, and the sandbox's DNS
/// relay forwards only the names that a rule lists, so a `.svc` host is
/// listed with its `.cluster.local` name too, as AX's own tests list their
/// echo server.
pub fn lookup_names(host: &str) -> Vec<String> {
    let mut names = vec![host.to_owned()];
    if host.ends_with(".svc") {
        names.push(format!("{host}.cluster.local"));
    }
    names
}

/// The host names of one rule for `hosts`: each host with its lookup names,
/// and no name twice, since Substrate takes the names as a set and refuses a
/// policy that repeats one. `x.ns.svc` and `x.ns.svc.cluster.local` both
/// name the second. Names keep the order of their first appearance.
pub fn rule_hostnames<'a>(hosts: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for name in hosts.into_iter().flat_map(lookup_names) {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct HostRule {
    pub hostnames: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ports: Option<Ports>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effects: Option<Effects>,
}

/// All ports, or the listed ones. As in Substrate's API (`Ports` in
/// `ateapi.proto`), "all ports" is the empty message `all: {}`, not a flag.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Ports {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub all: Option<AllPorts>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub numbers: Vec<u16>,
}

/// Every port. It has no fields (`AllPorts` in `ateapi.proto`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AllPorts {}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Effects {
    #[serde(default)]
    pub replace_headers: Vec<ReplaceHeader>,
}

/// A header that the gateway fills in: with a credential from a Secret, or
/// with a token about the actor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ReplaceHeader {
    pub header: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prefix: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_jwt: Option<ActorJwt>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ActorJwt {
    pub audiences: Vec<String>,
    pub expiration_seconds: i64,
}

impl EgressRule {
    /// The rule's protocol, as its key is written, and its hosts.
    pub fn kind_and_hosts(&self) -> (&'static str, &HostRule) {
        match self {
            EgressRule::Http(r) => ("http", r),
            EgressRule::Https(r) => ("https", r),
            EgressRule::TlsPassthrough(r) => ("tlsPassthrough", r),
        }
    }

    /// What is wrong with this rule, which is number `i` of its list, under
    /// the field path `egress[i]`.
    pub fn check(&self, i: usize, errors: &mut Errors) {
        let (kind, r) = self.kind_and_hosts();
        let at = |field: &str| format!("egress[{i}].{kind}.{field}");
        if r.hostnames.is_empty() || r.hostnames.iter().any(|h| h.is_empty()) {
            errors.push(at("hostnames"), "name at least one host, and no empty one");
        }
        if r.hostnames.len() > HOSTNAMES_MAX {
            errors.push(
                at("hostnames"),
                format!("at most {HOSTNAMES_MAX} host names, as Substrate's API accepts"),
            );
        }
        let mut seen = std::collections::BTreeSet::new();
        if let Some(twice) = r.hostnames.iter().find(|h| !seen.insert(h.as_str())) {
            errors.push(
                at("hostnames"),
                format!("{twice} is listed twice, and Substrate takes the names as a set"),
            );
        }
        if let Some(p) = &r.ports
            && p.all.is_some() == !p.numbers.is_empty()
        {
            errors.push(at("ports"), "give either all: {} or a list of numbers");
        }
        let headers = r.effects.as_ref().map_or(&[][..], |e| &e.replace_headers);
        if matches!(self, EgressRule::TlsPassthrough(_)) && r.effects.is_some() {
            errors.push(at("effects"), "TLS passed through has no effects");
        }
        for (j, h) in headers.iter().enumerate() {
            let field = format!("egress[{i}].{kind}.effects.replaceHeaders[{j}]");
            if h.header.is_empty() {
                errors.push(format!("{field}.header"), "name the header");
            }
            match (&h.credential_uri, &h.actor_jwt) {
                (Some(_), None) | (None, Some(_)) => {}
                _ => errors.push(
                    field.clone(),
                    "give either credentialUri or actorJwt, not both and not neither",
                ),
            }
            if let Some(j) = &h.actor_jwt {
                if j.audiences.is_empty() {
                    errors.push(format!("{field}.actorJwt.audiences"), "name an audience");
                }
                if !JWT_SECONDS.contains(&j.expiration_seconds) {
                    errors.push(
                        format!("{field}.actorJwt.expirationSeconds"),
                        "a token lasts 300 to 3600 seconds",
                    );
                }
            }
        }
    }
}
