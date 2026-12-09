// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The names of the actors the driver makes in Substrate (design sections 5
//! and 19.10).
//!
//! A session of an agent's serving route is `<agent>--<hash>`, and a
//! candidate session (design 19.10) `<agent>--p<hash>`. The hash is of the
//! caller and session, or of the tenant, so a name reveals neither, and a
//! candidate's hash covers its version too: the same session name on two
//! versions gives two actors, and never the serving session's. The mark `p`
//! is no hex digit, so the driver tells the two kinds apart by the name
//! alone: Substrate's actors carry no labels. The shapes are the record's
//! ([`tenir_record::actor`]), beside the shapes of the keeper's runs, so that
//! the names Tenir makes and the driver's reading of them cannot drift. A
//! template's name is not made here: the renderer writes it into the agent's
//! file (design section 19.2).

use sha2::{Digest, Sha256};
use tenir_record::Name;
use tenir_record::actor::{self, CANDIDATE_MARK, Made, SESSION_HASH_LEN};
use tenir_record::agent::AGENT_NAME_MAX;

use crate::Error;
use crate::caller::{CallerKind, VerifiedCaller};

/// Hex digits of an actor's hash: 80 bits, the record's
/// [`SESSION_HASH_LEN`].
///
/// **The hash is what makes a session its caller's, so it is long; never
/// shorten it for looks** (design 19.3). A session's actor is found by its
/// name alone, since Substrate's actors carry no labels, and the name is a
/// hash of things a caller knows or chooses: the agent, the caller's own
/// identity, which the agent's file lists, and the session's name. With a
/// short hash, a listed caller that knows another caller's session name could
/// search for a session name of its own that gives the same actor, and get
/// that caller's files: [`crate::Driver::open_session`] returns any actor of
/// that name, and nothing else tells the two apart.
pub const ACTOR_HASH: usize = SESSION_HASH_LEN;

// The longest agent name leaves room for `--`, the candidate's mark and the
// hash in a DNS label (63 characters, which Substrate's names follow): 40, 2,
// 1 and 20 are 63.
const _: () = assert!(AGENT_NAME_MAX + 2 + 1 + ACTOR_HASH <= Name::MAX);

const SESSION_NAME_MAX: usize = 64;

/// Who an actor serves. Each holds the verified caller that asks, with its
/// kind: a proof (a scenario run, a trial run, a candidate session) reaches
/// actors apart from those of real runs and serving sessions (design 19.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subject<'a> {
    /// A session of an agent that serves per session: the caller and the
    /// name it gave in `Tenir-Session`. A session belongs to its caller and
    /// its caller's kind, so another caller with the same name, or a
    /// scenario run of the same task, gets another actor.
    Session {
        caller: &'a VerifiedCaller,
        session: &'a str,
    },
    /// An agent that serves per tenant, and a caller that names no tenant:
    /// each caller is its own tenant, and each kind of it its own: a
    /// scenario run of a task is not the tenant its real runs are.
    CallerAsTenant { caller: &'a VerifiedCaller },
    /// An agent that serves per tenant, with the tenant that a trusted
    /// caller named in `Tenir-Tenant`, and that caller, so that `tenantsFrom`
    /// can be held. It is a different subject from a caller, even when the
    /// text is the same, and every trusted caller that names the same tenant
    /// reaches one actor: the hash leaves the caller out. A proof's tenant is
    /// its kind's: every scenario run that names `acme` reaches one actor,
    /// every trial run another, every candidate session a third, and none of
    /// them the serving tenant `acme` that real callers reach.
    Tenant {
        caller: &'a VerifiedCaller,
        tenant: &'a str,
    },
}

impl<'a> Subject<'a> {
    pub fn session(caller: &'a VerifiedCaller, session: &'a str) -> Result<Self, Error> {
        Ok(Self::Session {
            caller,
            session: check(session)?,
        })
    }

    pub fn tenant(caller: &'a VerifiedCaller, tenant: &'a str) -> Result<Self, Error> {
        Ok(Self::Tenant {
            caller,
            tenant: check(tenant)?,
        })
    }

    pub fn caller_as_tenant(caller: &'a VerifiedCaller) -> Self {
        Self::CallerAsTenant { caller }
    }

    /// The caller that asks.
    pub fn caller(&self) -> &'a VerifiedCaller {
        match self {
            Subject::Session { caller, .. }
            | Subject::CallerAsTenant { caller }
            | Subject::Tenant { caller, .. } => caller,
        }
    }
}

/// Which route a session is on: the agent's serving route, or the candidate
/// route of a version (design 19.10).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Route {
    /// `/<team>/<agent>/`: the version new sessions get.
    Serving,
    /// `/<team>/<agent>/_candidate/<version>/`: that version.
    Candidate(Name),
}

/// The kind of session an actor's name says it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Serving,
    Candidate,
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

/// The name of the actor that serves `subject` of `agent` on `route`.
pub fn actor_name(agent: &Name, subject: &Subject<'_>, route: &Route) -> Result<String, Error> {
    check_agent(agent)?;
    let fields = match route {
        Route::Serving => Fields::new("tenir.dev/session/v1").field(agent.as_str().as_bytes()),
        Route::Candidate(version) => Fields::new("tenir.dev/candidate/v1")
            .field(agent.as_str().as_bytes())
            .field(version.as_str().as_bytes()),
    };
    // The caller's kind is in every hash (design 19.3): a proof never
    // shares a session with real runs. A named tenant leaves the caller out,
    // so that every trusted caller that names it reaches one actor, and
    // keeps whether the caller is a proof, and which kind.
    let hash = match subject {
        Subject::Session { caller, session } => fields
            .field(b"session")
            .field(caller.kind().tag().as_bytes())
            .field(caller.to_string().as_bytes())
            .field(session.as_bytes()),
        Subject::CallerAsTenant { caller } => fields
            .field(b"caller-as-tenant")
            .field(caller.kind().tag().as_bytes())
            .field(caller.to_string().as_bytes()),
        Subject::Tenant { caller, tenant } => fields
            .field(b"tenant")
            .field(tenant_realm(caller.kind()).as_bytes())
            .field(tenant.as_bytes()),
    }
    .hex(ACTOR_HASH);
    Ok(match route {
        Route::Serving => format!("{agent}--{hash}"),
        Route::Candidate(_) => format!("{agent}--{CANDIDATE_MARK}{hash}"),
    })
}

/// Whose tenants a caller of `kind` reaches when it names one: real callers
/// (a run, a serving session, a pod) share the serving tenants, and each kind
/// of proof has tenants of its own.
fn tenant_realm(kind: CallerKind) -> &'static str {
    if kind.is_proof() {
        kind.tag()
    } else {
        "serving"
    }
}

/// The agent that an actor's name says it belongs to, and which kind of
/// session it is, if it has the shape of a session's name: `<agent>--<hash>`
/// or `<agent>--p<hash>`.
pub fn agent_of(actor: &str) -> Option<(&str, Kind)> {
    let (agent, made) = actor::made_by_tenir(actor)?;
    let kind = match made {
        Made::Session => Kind::Serving,
        Made::CandidateSession => Kind::Candidate,
        _ => return None,
    };
    (!agent.contains("--")).then_some((agent, kind))
}

/// Whether `actor` is a session of `agent`, of either kind.
pub fn is_session_of(agent: &Name, actor: &str) -> bool {
    agent_of(actor).is_some_and(|(a, _)| a == agent.as_str())
}

/// The kind of `actor` when it is a session of `agent`.
pub fn kind_of(agent: &Name, actor: &str) -> Option<Kind> {
    agent_of(actor).and_then(|(a, kind)| (a == agent.as_str()).then_some(kind))
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Route = Route::Serving;

    /// `text`, as a real run of a workload or a pod calls.
    fn caller(text: &str) -> VerifiedCaller {
        crate::testing::verified(&tenir_record::agent::Caller::parse(text).unwrap())
    }

    fn agent(text: &str) -> Name {
        Name::new(text).unwrap()
    }

    #[test]
    fn an_actor_is_the_agent_and_a_hash_of_whom_it_serves() {
        let a = agent("release-helper");
        let c = caller("support/nightly-triage");
        let name = actor_name(&a, &Subject::session(&c, "7f3a").unwrap(), &S).unwrap();
        assert!(name.starts_with("release-helper--"), "{name}");
        assert_eq!(name.len(), "release-helper--".len() + ACTOR_HASH);
        assert!(
            !name.contains("7f3a") && !name.contains("nightly"),
            "{name}"
        );
        // The same again, and a stable value (names live in Substrate).
        assert_eq!(
            name,
            actor_name(&a, &Subject::session(&c, "7f3a").unwrap(), &S).unwrap()
        );
        assert_eq!(name, "release-helper--355cdb553fb3876df1aa");
        assert_eq!(agent_of(&name), Some(("release-helper", Kind::Serving)));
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
        let one = actor_name(&a, &Subject::session(&c1, "main").unwrap(), &S).unwrap();
        let two = actor_name(&a, &Subject::session(&c2, "main").unwrap(), &S).unwrap();
        let again = actor_name(&a, &Subject::session(&c1, "other").unwrap(), &S).unwrap();
        assert_ne!(one, two);
        assert_ne!(one, again);
    }

    #[test]
    fn a_tenant_is_not_a_caller_and_a_session_is_not_a_tenant() {
        let a = agent("notes");
        let c = caller("support/nightly-triage");
        let by_caller = actor_name(&a, &Subject::caller_as_tenant(&c), &S).unwrap();
        // A trusted caller names a tenant that reads as another caller's
        // identity: it still reaches its own tenant's actor.
        let named = actor_name(
            &a,
            &Subject::tenant(&c, "support-nightly-triage").unwrap(),
            &S,
        )
        .unwrap();
        assert_ne!(by_caller, named);
        let session = actor_name(&a, &Subject::session(&c, "x").unwrap(), &S).unwrap();
        let tenant_x = actor_name(&a, &Subject::tenant(&c, "x").unwrap(), &S).unwrap();
        assert_ne!(session, tenant_x);
        // Every trusted caller that names the same tenant reaches one actor.
        assert_eq!(
            tenant_x,
            actor_name(&a, &Subject::tenant(&c, "x").unwrap(), &S).unwrap()
        );
    }

    #[test]
    fn fields_cannot_run_into_each_other() {
        let a = agent("notes");
        let (c1, c2) = (caller("ab/c"), caller("a/bc"));
        // "ab/c" + "d" and "a/bc" + "d" differ, and so do the pairs whose
        // concatenations are the same text.
        let one = actor_name(&a, &Subject::session(&c1, "d").unwrap(), &S).unwrap();
        let two = actor_name(&a, &Subject::session(&c2, "d").unwrap(), &S).unwrap();
        assert_ne!(one, two);
        let p1 = caller("pod:ns/ab");
        let p2 = caller("pod:ns/a");
        assert_ne!(
            actor_name(&a, &Subject::session(&p1, "c").unwrap(), &S).unwrap(),
            actor_name(&a, &Subject::session(&p2, "bc").unwrap(), &S).unwrap()
        );
    }

    #[test]
    fn the_same_session_of_two_agents_is_two_actors() {
        let c = caller("support/nightly-triage");
        let one = actor_name(&agent("notes"), &Subject::session(&c, "x").unwrap(), &S).unwrap();
        let two = actor_name(&agent("todos"), &Subject::session(&c, "x").unwrap(), &S).unwrap();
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
            assert!(matches!(
                Subject::tenant(&c, bad),
                Err(Error::BadSubject(_))
            ));
        }
        for ok in ["a", "7f3a", "A_b.c-d", &"x".repeat(64)] {
            assert!(Subject::session(&c, ok).is_ok(), "{ok:?}");
        }
    }

    #[test]
    fn an_agent_whose_actors_would_not_fit_is_refused() {
        let c = caller("support/nightly-triage");
        let subject = Subject::session(&c, "x").unwrap();
        // The record's one limit (G7), and no other.
        assert_eq!(AGENT_NAME_MAX, 40);
        let longest = agent(&"a".repeat(AGENT_NAME_MAX));
        let name = actor_name(&longest, &subject, &S).unwrap();
        assert_eq!(name.len(), AGENT_NAME_MAX + 2 + ACTOR_HASH, "{name}");
        assert!(name.len() <= Name::MAX);
        let too_long = agent(&"a".repeat(AGENT_NAME_MAX + 1));
        assert!(matches!(
            actor_name(&too_long, &subject, &S),
            Err(Error::NameTooLong { max: 40, .. })
        ));
        // The gate keeps `--` out of an agent's name; a name that has it is
        // refused here too, because the agent of an actor is read off it.
        assert!(matches!(
            actor_name(&agent("a--b"), &subject, &S),
            Err(Error::NameTooLong { .. })
        ));
    }

    #[test]
    fn the_agent_of_an_actor_is_read_only_off_a_session_s_name() {
        assert_eq!(
            agent_of("notes--0123456789abcdef0123"),
            Some(("notes", Kind::Serving))
        );
        assert_eq!(
            agent_of("notes--p0123456789abcdef0123"),
            Some(("notes", Kind::Candidate))
        );
        assert_eq!(agent_of("notes-1234"), None);
        assert_eq!(agent_of("notes--xyz"), None);
        assert_eq!(agent_of("--0123456789abcdef0123"), None);
        // A run of a task is a workload's actor, and no session.
        assert_eq!(agent_of("nightly--20261206t030200-7f3c"), None);
        // An AX task is named for its workload and a run id with one hyphen
        // (C12), which is not a session of anything.
        assert_eq!(agent_of("nightly-20261206t030200-7f3c"), None);
        // An agent's name holds no `--`.
        assert_eq!(agent_of("a--b--0123456789abcdef0123"), None);
    }

    #[test]
    fn a_candidate_session_is_its_version_s_and_never_a_serving_one() {
        let a = agent("notes");
        let c = caller("pod:tenir-runs-growth/tenir-scenario");
        let subject = Subject::session(&c, "s1").unwrap();
        let v3 = Route::Candidate(agent("v3"));
        let v4 = Route::Candidate(agent("v4"));
        let serving = actor_name(&a, &subject, &S).unwrap();
        let on_v3 = actor_name(&a, &subject, &v3).unwrap();
        let on_v4 = actor_name(&a, &subject, &v4).unwrap();
        assert_ne!(on_v3, on_v4);
        assert_ne!(on_v3, serving);
        assert!(on_v3.starts_with("notes--p"), "{on_v3}");
        assert_eq!(on_v3.len(), "notes--p".len() + ACTOR_HASH);
        assert_eq!(kind_of(&a, &on_v3), Some(Kind::Candidate));
        assert_eq!(kind_of(&a, &serving), Some(Kind::Serving));
        assert_eq!(kind_of(&agent("other"), &on_v3), None);
        // The hashes differ too, not only the mark.
        assert_ne!(&on_v3["notes--p".len()..], &serving["notes--".len()..]);
        // The longest agent's candidate name fits.
        let longest = agent(&"a".repeat(AGENT_NAME_MAX));
        assert_eq!(
            actor_name(&longest, &subject, &v3).unwrap().len(),
            Name::MAX
        );
    }

    #[test]
    fn a_session_s_hash_is_80_bits_and_never_shrinks() {
        // The hash alone makes a session its caller's (design 19.3): at 48
        // bits a listed caller could search, in about 2^48 tries, for a
        // session name of its own that names another caller's actor, and get
        // its files. 20 hexadecimal digits put that out of reach. A shorter
        // hash would look tidier and give sessions away: it must never
        // shrink.
        assert_eq!(ACTOR_HASH, 20);
        let c = caller("support/nightly-triage");
        let subject = Subject::session(&c, "7f3a").unwrap();
        let serving = actor_name(&agent("release-helper"), &subject, &S).unwrap();
        assert_eq!(serving.len(), "release-helper--".len() + 20, "{serving}");
        let candidate = actor_name(
            &agent("release-helper"),
            &subject,
            &Route::Candidate(agent("v2")),
        )
        .unwrap();
        assert_eq!(
            candidate.len(),
            "release-helper--p".len() + 20,
            "{candidate}"
        );
        // A name of the first build's 12 digits is no session.
        assert_eq!(agent_of("release-helper--edbd655f25ce"), None);
        assert_eq!(agent_of("release-helper--pedbd655f25ce"), None);
    }
}
