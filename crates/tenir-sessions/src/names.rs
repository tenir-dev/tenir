// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The names of what the driver makes in Substrate (spec section 5).
//!
//! An actor is `<agent>--<hash>`. The hash is of the caller and session, or
//! of the tenant, so a name reveals neither. An agent's name has no `--`, so
//! the agent of an actor is what comes before the first `--`. A template is
//! `<agent>-<hash>`, and the hash is of its content, because a template
//! cannot change: another content is another name.

use std::collections::BTreeSet;

use sha2::{Digest, Sha256};
use tenir_record::Name;
use tenir_record::agent::Caller;

use crate::Error;

/// Hex digits of an actor's hash: 48 bits. Two sessions get the same actor
/// only by colliding here, and a collision would give one caller another's
/// files, so this is as long as a 63 character name leaves room for.
pub const ACTOR_HASH: usize = 12;

/// Hex digits of a template's hash.
pub const TEMPLATE_HASH: usize = 8;

/// The longest agent name whose actors' names fit in a DNS label (63
/// characters, which Substrate's names follow): `<agent>--<hash>`.
pub const AGENT_NAME_MAX: usize = Name::MAX - 2 - ACTOR_HASH;

const SESSION_NAME_MAX: usize = 64;

/// Who an actor serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subject<'a> {
    /// A session of an agent that serves per session: the caller and the
    /// name it gave in `Tenir-Session`. A session belongs to its caller, so
    /// another caller with the same name gets another actor.
    Session {
        caller: &'a Caller,
        session: &'a str,
    },
    /// An agent that serves per tenant, without `tenantsFrom`: each caller is
    /// its own tenant.
    CallerAsTenant { caller: &'a Caller },
    /// An agent that serves per tenant, with `tenantsFrom`: the tenant that a
    /// trusted caller named in `Tenir-Tenant`. It is a different subject
    /// from a caller, even when the text is the same.
    Tenant { tenant: &'a str },
}

impl<'a> Subject<'a> {
    pub fn session(caller: &'a Caller, session: &'a str) -> Result<Self, Error> {
        Ok(Self::Session {
            caller,
            session: check(session)?,
        })
    }

    pub fn tenant(tenant: &'a str) -> Result<Self, Error> {
        Ok(Self::Tenant {
            tenant: check(tenant)?,
        })
    }

    pub fn caller_as_tenant(caller: &'a Caller) -> Self {
        Self::CallerAsTenant { caller }
    }
}

/// A session or tenant name that the door passes on: 1 to 64 letters,
/// digits, `.`, `_` or `-`.
fn check(name: &str) -> Result<&str, Error> {
    let ok = !name.is_empty()
        && name.len() <= SESSION_NAME_MAX
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if ok {
        Ok(name)
    } else {
        Err(Error::BadSubject(name.to_owned()))
    }
}

/// A hash of fields that cannot run into each other: each is written with
/// its length first.
struct Fields(Sha256);

impl Fields {
    fn new(domain: &str) -> Self {
        let mut hash = Sha256::new();
        hash.update(domain.as_bytes());
        hash.update([0]);
        Self(hash)
    }

    fn field(mut self, bytes: &[u8]) -> Self {
        self.0.update((bytes.len() as u64).to_be_bytes());
        self.0.update(bytes);
        self
    }

    fn hex(self, digits: usize) -> String {
        let bytes = self.0.finalize();
        let mut text = String::with_capacity(bytes.len() * 2);
        for b in bytes.iter() {
            text.push_str(&format!("{b:02x}"));
        }
        text.truncate(digits);
        text
    }
}

fn check_agent(agent: &Name) -> Result<(), Error> {
    if agent.as_str().len() > AGENT_NAME_MAX || agent.as_str().contains("--") {
        return Err(Error::NameTooLong {
            agent: agent.as_str().to_owned(),
            max: AGENT_NAME_MAX,
        });
    }
    Ok(())
}

/// The name of the actor that serves `subject` of `agent`.
pub fn actor_name(agent: &Name, subject: &Subject<'_>) -> Result<String, Error> {
    check_agent(agent)?;
    let fields = Fields::new("tenir.dev/session/v1").field(agent.as_str().as_bytes());
    let hash = match subject {
        Subject::Session { caller, session } => fields
            .field(b"session")
            .field(caller.to_string().as_bytes())
            .field(session.as_bytes()),
        Subject::CallerAsTenant { caller } => fields
            .field(b"caller-as-tenant")
            .field(caller.to_string().as_bytes()),
        Subject::Tenant { tenant } => fields.field(b"tenant").field(tenant.as_bytes()),
    }
    .hex(ACTOR_HASH);
    Ok(format!("{agent}--{hash}"))
}

/// The agent that an actor's name says it belongs to, if it has the shape of
/// a session's name: `<agent>--<hash>`.
pub fn agent_of(actor: &str) -> Option<&str> {
    let (agent, hash) = actor.split_once("--")?;
    let shaped = hash.len() == ACTOR_HASH && hash.bytes().all(|b| b.is_ascii_hexdigit());
    (shaped && !agent.is_empty()).then_some(agent)
}

/// Whether `actor` is a session of `agent`.
pub fn is_session_of(agent: &Name, actor: &str) -> bool {
    agent_of(actor) == Some(agent.as_str())
}

/// The name of the template whose content is `content`, the encoding of the
/// template without its name, for the version `version` of `agent`.
pub fn template_name(agent: &Name, version: &Name, content: &[u8]) -> String {
    let hash = Fields::new("tenir.dev/template/v1")
        .field(agent.as_str().as_bytes())
        .field(version.as_str().as_bytes())
        .field(content)
        .hex(TEMPLATE_HASH);
    format!("{agent}-{hash}")
}

/// The kept directories in the order that numbers their volumes: sorted, so
/// that two versions that keep the same directories have the same volumes
/// and the same volume mounts (C8), however their files list them.
pub fn kept_in_order<'a>(
    dirs: impl IntoIterator<Item = &'a tenir_record::agent::KeptDir>,
) -> Vec<&'a str> {
    dirs.into_iter()
        .map(|d| d.as_str())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caller(text: &str) -> Caller {
        Caller::parse(text).unwrap()
    }

    fn agent(text: &str) -> Name {
        Name::new(text).unwrap()
    }

    #[test]
    fn an_actor_is_the_agent_and_a_hash_of_whom_it_serves() {
        let a = agent("release-helper");
        let c = caller("support/nightly-triage");
        let name = actor_name(&a, &Subject::session(&c, "7f3a").unwrap()).unwrap();
        assert!(name.starts_with("release-helper--"), "{name}");
        assert_eq!(name.len(), "release-helper--".len() + ACTOR_HASH);
        assert!(
            !name.contains("7f3a") && !name.contains("nightly"),
            "{name}"
        );
        // The same again, and a stable value (names live in Substrate).
        assert_eq!(
            name,
            actor_name(&a, &Subject::session(&c, "7f3a").unwrap()).unwrap()
        );
        assert_eq!(name, "release-helper--edbd655f25ce");
        assert_eq!(agent_of(&name), Some("release-helper"));
        assert!(is_session_of(&a, &name));
        assert!(!is_session_of(&agent("other"), &name));
    }

    #[test]
    fn two_callers_with_the_same_session_name_get_two_actors() {
        let a = agent("notes");
        let (c1, c2) = (
            caller("support/nightly-triage"),
            caller("pod:support/helpdesk"),
        );
        let one = actor_name(&a, &Subject::session(&c1, "main").unwrap()).unwrap();
        let two = actor_name(&a, &Subject::session(&c2, "main").unwrap()).unwrap();
        let again = actor_name(&a, &Subject::session(&c1, "other").unwrap()).unwrap();
        assert_ne!(one, two);
        assert_ne!(one, again);
    }

    #[test]
    fn a_tenant_is_not_a_caller_and_a_session_is_not_a_tenant() {
        let a = agent("notes");
        let c = caller("support/nightly-triage");
        let by_caller = actor_name(&a, &Subject::caller_as_tenant(&c)).unwrap();
        // A trusted caller names a tenant that reads as another caller's
        // identity: it still reaches its own tenant's actor.
        let named = actor_name(&a, &Subject::tenant("support-nightly-triage").unwrap()).unwrap();
        assert_ne!(by_caller, named);
        let session = actor_name(&a, &Subject::session(&c, "x").unwrap()).unwrap();
        let tenant_x = actor_name(&a, &Subject::tenant("x").unwrap()).unwrap();
        assert_ne!(session, tenant_x);
        // Every trusted caller that names the same tenant reaches one actor.
        assert_eq!(
            tenant_x,
            actor_name(&a, &Subject::tenant("x").unwrap()).unwrap()
        );
    }

    #[test]
    fn fields_cannot_run_into_each_other() {
        let a = agent("notes");
        let (c1, c2) = (caller("ab/c"), caller("a/bc"));
        // "ab/c" + "d" and "a/bc" + "d" differ, and so do the pairs whose
        // concatenations are the same text.
        let one = actor_name(&a, &Subject::session(&c1, "d").unwrap()).unwrap();
        let two = actor_name(&a, &Subject::session(&c2, "d").unwrap()).unwrap();
        assert_ne!(one, two);
        let p1 = caller("pod:ns/ab");
        let p2 = caller("pod:ns/a");
        assert_ne!(
            actor_name(&a, &Subject::session(&p1, "c").unwrap()).unwrap(),
            actor_name(&a, &Subject::session(&p2, "bc").unwrap()).unwrap()
        );
    }

    #[test]
    fn the_same_session_of_two_agents_is_two_actors() {
        let c = caller("support/nightly-triage");
        let one = actor_name(&agent("notes"), &Subject::session(&c, "x").unwrap()).unwrap();
        let two = actor_name(&agent("todos"), &Subject::session(&c, "x").unwrap()).unwrap();
        assert_ne!(
            one.split_once("--").unwrap().1,
            two.split_once("--").unwrap().1
        );
    }

    #[test]
    fn a_name_that_cannot_be_a_session_is_refused() {
        let c = caller("support/nightly-triage");
        for bad in ["", "a b", "a/b", "é", &"x".repeat(65)] {
            assert!(
                matches!(Subject::session(&c, bad), Err(Error::BadSubject(_))),
                "{bad:?}"
            );
            assert!(matches!(Subject::tenant(bad), Err(Error::BadSubject(_))));
        }
        for ok in ["a", "7f3a", "A_b.c-d", &"x".repeat(64)] {
            assert!(Subject::session(&c, ok).is_ok(), "{ok:?}");
        }
    }

    #[test]
    fn an_agent_whose_actors_would_not_fit_is_refused() {
        let c = caller("support/nightly-triage");
        let subject = Subject::session(&c, "x").unwrap();
        let longest = agent(&"a".repeat(AGENT_NAME_MAX));
        let name = actor_name(&longest, &subject).unwrap();
        assert_eq!(name.len(), Name::MAX, "{name}");
        let too_long = agent(&"a".repeat(AGENT_NAME_MAX + 1));
        assert!(matches!(
            actor_name(&too_long, &subject),
            Err(Error::NameTooLong { max: 49, .. })
        ));
        // The gate keeps `--` out of an agent's name; a name that has it is
        // refused here too, because the agent of an actor is read off it.
        assert!(matches!(
            actor_name(&agent("a--b"), &subject),
            Err(Error::NameTooLong { .. })
        ));
    }

    #[test]
    fn the_agent_of_an_actor_is_read_only_off_a_session_s_name() {
        assert_eq!(agent_of("notes--0123456789ab"), Some("notes"));
        assert_eq!(agent_of("notes-1234"), None);
        assert_eq!(agent_of("notes--xyz"), None);
        assert_eq!(agent_of("--0123456789ab"), None);
        // An AX task is named for its workload and a run id with one hyphen
        // (C12), which is not a session of anything.
        assert_eq!(agent_of("nightly-20261206t030200-7f3c"), None);
    }

    #[test]
    fn a_template_is_named_for_its_content() {
        let (a, v) = (agent("notes"), agent("v1"));
        let one = template_name(&a, &v, b"content");
        assert!(one.starts_with("notes-"), "{one}");
        assert_eq!(one.len(), "notes-".len() + TEMPLATE_HASH);
        assert_eq!(one, template_name(&a, &v, b"content"));
        assert_ne!(one, template_name(&a, &v, b"content2"));
        assert_ne!(one, template_name(&a, &agent("v2"), b"content"));
        assert_ne!(one, template_name(&agent("todos"), &v, b"content"));
    }

    #[test]
    fn kept_directories_are_numbered_in_a_fixed_order() {
        use tenir_record::agent::KeptDir;
        let dirs = |texts: &[&str]| -> Vec<KeptDir> {
            texts.iter().map(|t| KeptDir::parse(t).unwrap()).collect()
        };
        let (a, b) = (dirs(&["/data", "/cache"]), dirs(&["/cache", "/data"]));
        assert_eq!(kept_in_order(&a), ["/cache", "/data"]);
        assert_eq!(kept_in_order(&a), kept_in_order(&b));
    }
}
