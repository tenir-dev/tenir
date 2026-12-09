// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Who is asking (design 19.3): the caller that the door's verified claims
//! name, as the one type the driver decides on.
//!
//! **The door alone checks a token.** Envoy's JWT filter at the door checks
//! each token's signature against its issuer's keys, its issuer value, its
//! audience (the door's address) and its expiry, and hands the claims of a
//! token that passed to the driver, under a key of its own for each issuer
//! ([`POD_CLAIMS`], [`ACTOR_CLAIMS`]). The driver checks none of that again:
//! a [`VerifiedCaller`] must never be made from anything but those verified
//! claims, never from a header or a token the request carries.
//!
//! **The issuer decides the kind of caller, before anything reads the
//! subject.** The authorisation server hands what the door gave it, each
//! key's subject present or absent, to [`VerifiedCaller::from_door`], the one
//! way to make a caller: exactly one issuer gives the caller, both or neither
//! is refused. A subject is never read for its kind, so a token of one issuer
//! cannot stand in for the other's.
//!
//! - **Substrate's issuer names an actor.** The subject is
//!   `actor/<atespace>/<actor>`. The atespace is the team, and the workload is
//!   the text before the last `--` of the actor's name. The actor is admitted
//!   only when its suffix has one of the shapes Tenir makes (a run's id, a
//!   scenario's or a trial's run, a session's hash: [`tenir_record::actor`]).
//!   Anything else is nobody. The shape is not the whole guard: a task too
//!   long to run under `--` whose own name ends in one of these shapes reads
//!   as a run of a shorter name ([`tenir_record::actor::Made`]), and what
//!   stops it is that only a workload that names `reach.agents` gets a token
//!   for the door, and the gate caps such a workload's name (design 19.3). The shape also says which kind of actor calls
//!   ([`CallerKind`]): admission goes by the workload, and the kind goes into
//!   the hash of the session it reaches, so a proof never shares a session
//!   with real runs.
//! - **The API server's issuer names a pod.** The subject is
//!   `system:serviceaccount:<namespace>:<account>`, and the caller is
//!   `pod:<namespace>/<account>`.

use std::fmt;

use tenir_record::Name;
use tenir_record::actor::{self, Made};
use tenir_record::agent::Caller;
use tenir_record::values::WorkloadRef;

use crate::ask::Refusal;

/// The key under which the door hands the driver the claims of a token from
/// the API server's issuer: a pod's service account.
pub const POD_CLAIMS: &str = "pod_claims";

/// The key under which the door hands the driver the claims of a token from
/// Agent Substrate's issuer: an actor.
pub const ACTOR_CLAIMS: &str = "actor_claims";

/// Which issuer's verified claims the door handed over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Issuer {
    /// The Kubernetes API server: the subject names a pod's service account.
    ApiServer,
    /// Agent Substrate: the subject names an actor.
    Substrate,
}

impl Issuer {
    /// The issuer whose claims the door puts under `key`, if it is one of the
    /// two keys.
    pub fn of_key(key: &str) -> Option<Self> {
        match key {
            POD_CLAIMS => Some(Issuer::ApiServer),
            ACTOR_CLAIMS => Some(Issuer::Substrate),
            _ => None,
        }
    }

    /// The key the door puts this issuer's claims under.
    pub fn key(self) -> &'static str {
        match self {
            Issuer::ApiServer => POD_CLAIMS,
            Issuer::Substrate => ACTOR_CLAIMS,
        }
    }
}

impl fmt::Display for Issuer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Issuer::ApiServer => "the API server",
            Issuer::Substrate => "Agent Substrate",
        })
    }
}

/// Which kind of caller the verified claims name: a pod, or which of the
/// actors Tenir makes. A scenario run, a trial run and a candidate session
/// are proofs: each is admitted as its workload, and reaches sessions apart
/// from those of its workload's real runs and serving sessions (design 19.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CallerKind {
    /// A pod, through its service account.
    Pod,
    /// A real run of a task: `<task>--<run id>`.
    Run,
    /// A scenario's run of a task: `<task>--s<6 hex>-<run id>`. A proof.
    ScenarioRun,
    /// A trial's run of a task: `<task>--t<number>-<run id>`. A proof.
    TrialRun,
    /// A serving session of an agent, calling another agent:
    /// `<agent>--<hash>`.
    Session,
    /// A candidate session of an agent, calling another agent:
    /// `<agent>--p<hash>`. A proof.
    CandidateSession,
}

impl CallerKind {
    fn of(made: Made) -> Self {
        match made {
            Made::Run => CallerKind::Run,
            Made::ScenarioRun => CallerKind::ScenarioRun,
            Made::TrialRun => CallerKind::TrialRun,
            Made::Session => CallerKind::Session,
            Made::CandidateSession => CallerKind::CandidateSession,
        }
    }

    /// Whether this kind of caller proves something rather than serves:
    /// a scenario run, a trial run, a candidate session.
    pub fn is_proof(self) -> bool {
        matches!(
            self,
            CallerKind::ScenarioRun | CallerKind::TrialRun | CallerKind::CandidateSession
        )
    }

    /// The text that names this kind in the hash of a session's actor. It
    /// never changes: names live in Substrate.
    pub(crate) fn tag(self) -> &'static str {
        match self {
            CallerKind::Pod => "pod",
            CallerKind::Run => "run",
            CallerKind::ScenarioRun => "scenario-run",
            CallerKind::TrialRun => "trial-run",
            CallerKind::Session => "session",
            CallerKind::CandidateSession => "candidate-session",
        }
    }
}

impl fmt::Display for CallerKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            CallerKind::Pod => "a pod",
            CallerKind::Run => "a run",
            CallerKind::ScenarioRun => "a scenario run",
            CallerKind::TrialRun => "a trial run",
            CallerKind::Session => "an agent's session",
            CallerKind::CandidateSession => "an agent's candidate session",
        })
    }
}

/// What the door handed the driver about one request: the subject of each
/// issuer's verified claims, under that issuer's key ([`POD_CLAIMS`],
/// [`ACTOR_CLAIMS`]), each present or absent. The server fills it from the
/// door's metadata alone, never from the request's headers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DoorClaims<'a> {
    /// The `sub` claim under [`POD_CLAIMS`]: the API server's issuer.
    pub pod: Option<&'a str>,
    /// The `sub` claim under [`ACTOR_CLAIMS`]: Agent Substrate's issuer.
    pub actor: Option<&'a str>,
}

/// A caller whose token the door verified.
///
/// **The door alone has checked the token**: its signature against the
/// issuer's keys, its issuer value, its audience and its expiry. This type
/// trusts that and checks none of it again, so it must never be made from
/// anything but the door's verified claims ([`VerifiedCaller::from_door`],
/// the only way to make one): never from a request's header, a token the
/// request carries, or a name a caller gives.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct VerifiedCaller {
    caller: Caller,
    kind: CallerKind,
}

impl VerifiedCaller {
    /// The caller that the door's verified claims name: exactly one issuer's
    /// claims give the caller. Claims under both keys are refused, since one
    /// request carries one token, and so is a request with neither, which
    /// the door should not have passed on. Each refusal names its rule.
    pub fn from_door(claims: DoorClaims<'_>) -> Result<Self, Refusal> {
        match (claims.pod, claims.actor) {
            (Some(subject), None) => Self::from_claims(Issuer::ApiServer, subject),
            (None, Some(subject)) => Self::from_claims(Issuer::Substrate, subject),
            (Some(_), Some(_)) => Err(Refusal::BothIssuers),
            (None, None) => Err(Refusal::NoIssuer),
        }
    }

    /// The caller that `subject`, a verified claim of `issuer`'s token, names.
    /// It refuses, with the rule, a subject that is not of the shape its
    /// issuer gives, and an actor whose name Tenir did not make.
    fn from_claims(issuer: Issuer, subject: &str) -> Result<Self, Refusal> {
        let not = || Refusal::NotASubject {
            issuer,
            subject: subject.to_owned(),
        };
        match issuer {
            Issuer::Substrate => {
                let rest = subject.strip_prefix("actor/").ok_or_else(not)?;
                let (atespace, actor) = rest.split_once('/').ok_or_else(not)?;
                let team = Name::new(atespace).map_err(|_| not())?;
                let (workload, made) =
                    actor::made_by_tenir(actor).ok_or_else(|| Refusal::NotAWorkload {
                        actor: rest.to_owned(),
                    })?;
                let name = Name::new(workload).map_err(|_| not())?;
                Ok(Self {
                    caller: Caller::Workload(WorkloadRef { team, name }),
                    kind: CallerKind::of(made),
                })
            }
            Issuer::ApiServer => {
                let rest = subject
                    .strip_prefix("system:serviceaccount:")
                    .ok_or_else(not)?;
                let (namespace, account) = rest.split_once(':').ok_or_else(not)?;
                if account.contains(':') {
                    return Err(not());
                }
                let caller =
                    Caller::parse(&format!("pod:{namespace}/{account}")).map_err(|_| not())?;
                Ok(Self {
                    caller,
                    kind: CallerKind::Pod,
                })
            }
        }
    }

    /// The caller, as an agent's file lists callers: admission goes by it.
    pub fn caller(&self) -> &Caller {
        &self.caller
    }

    /// Which kind of caller it is: it goes into the hash of the sessions it
    /// reaches.
    pub fn kind(&self) -> CallerKind {
        self.kind
    }
}

impl fmt::Display for VerifiedCaller {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.caller.fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(issuer: Issuer, subject: &str) -> Result<String, Refusal> {
        VerifiedCaller::from_claims(issuer, subject).map(|c| c.to_string())
    }

    #[test]
    fn an_actor_of_a_run_a_scenario_a_trial_or_a_session_is_its_workload_and_its_kind() {
        for (actor, caller, kind) in [
            (
                "nightly--20261120t070003-7f3a",
                "growth/nightly",
                CallerKind::Run,
            ),
            (
                "nightly--x--20261120t070003-7f3a",
                "growth/nightly--x",
                CallerKind::Run,
            ),
            (
                "nightly--s1f2e3d-20261120t070003-7f3a",
                "growth/nightly",
                CallerKind::ScenarioRun,
            ),
            (
                "nightly--t214-20261120t070003-7f3a",
                "growth/nightly",
                CallerKind::TrialRun,
            ),
            (
                "release-helper--edbd655f25ce1938acaf",
                "growth/release-helper",
                CallerKind::Session,
            ),
            (
                "release-helper--pedbd655f25ce1938acaf",
                "growth/release-helper",
                CallerKind::CandidateSession,
            ),
        ] {
            let verified =
                VerifiedCaller::from_claims(Issuer::Substrate, &format!("actor/growth/{actor}"))
                    .unwrap();
            assert_eq!(verified.to_string(), caller, "{actor}");
            assert_eq!(verified.kind(), kind, "{actor}");
            assert_eq!(
                kind.is_proof(),
                matches!(
                    kind,
                    CallerKind::ScenarioRun | CallerKind::TrialRun | CallerKind::CandidateSession
                )
            );
        }
        let pod = VerifiedCaller::from_claims(
            Issuer::ApiServer,
            "system:serviceaccount:support:helpdesk",
        )
        .unwrap();
        assert_eq!(pod.kind(), CallerKind::Pod);
        assert!(!pod.kind().is_proof());
    }

    #[test]
    fn an_actor_tenir_did_not_name_is_nobody() {
        for actor in [
            // No `--`: a run named as on main, or anything else.
            "nightly-20261120t070003-7f3a",
            "nightly",
            // N8: a task whose own name holds `--`, under main's one-hyphen name.
            "nightly--yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy-20261120t070003-7f3a",
            "nightly--x",
            "nightly--edbd655f25c",
            // The first build's 12-digit hash is no session's.
            "release-helper--edbd655f25ce",
        ] {
            assert!(
                matches!(
                    of(Issuer::Substrate, &format!("actor/growth/{actor}")),
                    Err(Refusal::NotAWorkload { .. })
                ),
                "{actor}"
            );
        }
    }

    #[test]
    fn a_long_task_whose_name_ends_in_a_scenario_s_shape_reads_as_another_task_s_scenario_run() {
        // `<30 characters>--s1a2b3c` is too long to run under `--`, so it runs
        // under one hyphen, and its actor reads as a scenario run of the task
        // named by its first 30 characters. Design 19.3: the gate's cap on a
        // task that reaches agents, and the token that only such a task
        // carries to the door, stop it; this reading does not.
        let shorter = "a".repeat(30);
        let caller = VerifiedCaller::from_claims(
            Issuer::Substrate,
            &format!("actor/growth/{shorter}--s1a2b3c-20261120t070003-7f3a"),
        )
        .unwrap();
        assert_eq!(caller.to_string(), format!("growth/{shorter}"));
        assert_eq!(caller.kind(), CallerKind::ScenarioRun);
    }

    #[test]
    fn a_pod_is_its_namespace_and_account() {
        assert_eq!(
            of(Issuer::ApiServer, "system:serviceaccount:support:helpdesk").as_deref(),
            Ok("pod:support/helpdesk")
        );
        assert_eq!(
            of(
                Issuer::ApiServer,
                "system:serviceaccount:tenir-runs-growth:tenir-scenario"
            )
            .as_deref(),
            Ok("pod:tenir-runs-growth/tenir-scenario")
        );
    }

    #[test]
    fn the_issuer_decides_the_kind_and_the_subject_never_does() {
        // An actor's subject under the API server's key is nobody, and a
        // pod's under Substrate's, whatever the text says.
        for (issuer, subject) in [
            (
                Issuer::ApiServer,
                "actor/growth/nightly--20261120t070003-7f3a",
            ),
            (Issuer::Substrate, "system:serviceaccount:support:helpdesk"),
            (Issuer::Substrate, "actor/growth"),
            (
                Issuer::Substrate,
                "actor/Growth/nightly--20261120t070003-7f3a",
            ),
            (Issuer::ApiServer, "system:serviceaccount:support"),
            (Issuer::ApiServer, "system:serviceaccount:support:a:b"),
            (Issuer::ApiServer, "system:serviceaccount:Support:helpdesk"),
            (Issuer::ApiServer, "pod:support/helpdesk"),
            (Issuer::ApiServer, ""),
        ] {
            assert!(
                matches!(of(issuer, subject), Err(Refusal::NotASubject { .. })),
                "{issuer:?} {subject}: {:?}",
                of(issuer, subject)
            );
        }
    }

    #[test]
    fn the_door_s_claims_give_a_caller_only_under_exactly_one_issuer_s_key() {
        let pod = "system:serviceaccount:support:helpdesk";
        let actor = "actor/growth/nightly--20261120t070003-7f3a";
        let from = |claims| VerifiedCaller::from_door(claims).map(|c| (c.to_string(), c.kind()));
        assert_eq!(
            from(DoorClaims {
                pod: Some(pod),
                actor: None
            }),
            Ok(("pod:support/helpdesk".to_owned(), CallerKind::Pod))
        );
        assert_eq!(
            from(DoorClaims {
                pod: None,
                actor: Some(actor)
            }),
            Ok(("growth/nightly".to_owned(), CallerKind::Run))
        );
        // Both keys: one request carries one token, so this is refused,
        // whichever subject either holds.
        assert_eq!(
            from(DoorClaims {
                pod: Some(pod),
                actor: Some(actor)
            }),
            Err(Refusal::BothIssuers)
        );
        assert_eq!(from(DoorClaims::default()), Err(Refusal::NoIssuer));
        // A subject under the other issuer's key is read by that key's rules.
        assert!(matches!(
            from(DoorClaims {
                pod: Some(actor),
                actor: None
            }),
            Err(Refusal::NotASubject {
                issuer: Issuer::ApiServer,
                ..
            })
        ));
        assert!(matches!(
            from(DoorClaims {
                pod: None,
                actor: Some(pod)
            }),
            Err(Refusal::NotASubject {
                issuer: Issuer::Substrate,
                ..
            })
        ));
    }

    #[test]
    fn each_issuer_has_its_own_key() {
        assert_eq!(Issuer::of_key("pod_claims"), Some(Issuer::ApiServer));
        assert_eq!(Issuer::of_key("actor_claims"), Some(Issuer::Substrate));
        assert_eq!(Issuer::of_key("claims"), None);
        for issuer in [Issuer::ApiServer, Issuer::Substrate] {
            assert_eq!(Issuer::of_key(issuer.key()), Some(issuer));
        }
    }
}
