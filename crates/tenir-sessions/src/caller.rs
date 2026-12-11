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
//!
//! **A token's life is bounded here** (design 6.2, register S45 b). The door
//! checks a token's expiry and asks nobody whether its pod or account still
//! exists, so what bounds a stolen token is its own life, which for a pod's
//! token the requester chose. The driver reads it from the same verified
//! claims, `exp` less `iat`:
//!
//! - **A pod's token** lives at most [`POD_TOKEN_LONGEST_SECONDS`], one hour,
//!   the kubelet's default for a projected token, and is bound to a pod: its
//!   claims carry `kubernetes.io.pod`, with the pod's `name` and `uid`, as
//!   every projected token does. A token made for an account by hand, with
//!   no pod, is refused, and so is one that lacks `iat` or `exp`.
//! - **An actor's token** lives at most [`ACTOR_TOKEN_LONGEST_SECONDS`]: the
//!   egress rule Tenir renders for the door asks Agent Substrate's gateway
//!   for 900 s ([`tenir_record::actor::ACTOR_TOKEN_SECONDS`], which the
//!   door's render writes), and Substrate's tokens carry `iat` and `exp`
//!   (`MintActorJwtResponse`). Its `nbf` is five minutes before `iat`, so
//!   `iat`, not `nbf`, is read.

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

/// The longest life of a pod's token the driver takes, `exp` less `iat`, in
/// seconds: the kubelet's default for a projected token.
pub const POD_TOKEN_LONGEST_SECONDS: i64 = 3600;

/// The longest life of an actor's token the driver takes, `exp` less `iat`,
/// in seconds: what the egress rule Tenir renders for the door asks for, the
/// render's own constant, [`tenir_record::actor::ACTOR_TOKEN_SECONDS`].
pub const ACTOR_TOKEN_LONGEST_SECONDS: i64 = tenir_record::actor::ACTOR_TOKEN_SECONDS as i64;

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

/// What the door handed the driver about one request: the claims the driver
/// reads of each issuer's verified token, under that issuer's key
/// ([`POD_CLAIMS`], [`ACTOR_CLAIMS`]), each present or absent. The server
/// fills it from the door's metadata alone, never from the request's
/// headers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DoorClaims<'a> {
    /// Under [`POD_CLAIMS`]: the API server's issuer.
    pub pod: Option<TokenClaims<'a>>,
    /// Under [`ACTOR_CLAIMS`]: Agent Substrate's issuer.
    pub actor: Option<TokenClaims<'a>>,
}

/// The claims of one verified token that the driver reads.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenClaims<'a> {
    /// `sub`.
    pub sub: &'a str,
    /// `iat`, when it is a whole number.
    pub iat: Option<i64>,
    /// `exp`, when it is a whole number.
    pub exp: Option<i64>,
    /// Whether `kubernetes.io.pod` names a pod, with a `name` and a `uid`
    /// that are not empty: a projected token's binding to its pod.
    pub pod_bound: bool,
}

#[cfg(test)]
impl<'a> TokenClaims<'a> {
    /// A pod's projected token for `sub`, as the kubelet asks for it by
    /// default: one hour, bound to its pod.
    pub(crate) fn projected(sub: &'a str) -> Self {
        Self {
            sub,
            iat: Some(1_796_949_610),
            exp: Some(1_796_949_610 + POD_TOKEN_LONGEST_SECONDS),
            pod_bound: true,
        }
    }

    /// An actor's token for `sub`, as Agent Substrate's gateway mints it for
    /// the rule Tenir renders: 900 s.
    pub(crate) fn minted(sub: &'a str) -> Self {
        Self {
            sub,
            iat: Some(1_796_949_610),
            exp: Some(1_796_949_610 + ACTOR_TOKEN_LONGEST_SECONDS),
            pod_bound: false,
        }
    }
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
    ///
    /// The token's life and binding are judged after its subject (the
    /// module's "A token's life is bounded here").
    pub fn from_door(claims: DoorClaims<'_>) -> Result<Self, Refusal> {
        let (issuer, token) = match (claims.pod, claims.actor) {
            (Some(token), None) => (Issuer::ApiServer, token),
            (None, Some(token)) => (Issuer::Substrate, token),
            (Some(_), Some(_)) => return Err(Refusal::BothIssuers),
            (None, None) => return Err(Refusal::NoIssuer),
        };
        let caller = Self::from_claims(issuer, token.sub)?;
        life(issuer, &token)?;
        Ok(caller)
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

/// Whether `token`, of `issuer`, lives no longer than the driver takes, and
/// a pod's is bound to a pod.
fn life(issuer: Issuer, token: &TokenClaims<'_>) -> Result<(), Refusal> {
    let (Some(iat), Some(exp)) = (token.iat, token.exp) else {
        return Err(Refusal::TokenLifeUnknown { issuer });
    };
    let most = match issuer {
        Issuer::ApiServer => POD_TOKEN_LONGEST_SECONDS,
        Issuer::Substrate => ACTOR_TOKEN_LONGEST_SECONDS,
    };
    let lives = exp.saturating_sub(iat);
    if lives > most {
        return Err(Refusal::TokenLivesTooLong {
            issuer,
            lives,
            most,
        });
    }
    if issuer == Issuer::ApiServer && !token.pod_bound {
        return Err(Refusal::NotBoundToAPod);
    }
    Ok(())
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
                pod: Some(TokenClaims::projected(pod)),
                actor: None
            }),
            Ok(("pod:support/helpdesk".to_owned(), CallerKind::Pod))
        );
        assert_eq!(
            from(DoorClaims {
                pod: None,
                actor: Some(TokenClaims::minted(actor))
            }),
            Ok(("growth/nightly".to_owned(), CallerKind::Run))
        );
        // Both keys: one request carries one token, so this is refused,
        // whichever subject either holds.
        assert_eq!(
            from(DoorClaims {
                pod: Some(TokenClaims::projected(pod)),
                actor: Some(TokenClaims::minted(actor))
            }),
            Err(Refusal::BothIssuers)
        );
        assert_eq!(from(DoorClaims::default()), Err(Refusal::NoIssuer));
        // A subject under the other issuer's key is read by that key's rules.
        assert!(matches!(
            from(DoorClaims {
                pod: Some(TokenClaims::projected(actor)),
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
                actor: Some(TokenClaims::minted(pod))
            }),
            Err(Refusal::NotASubject {
                issuer: Issuer::Substrate,
                ..
            })
        ));
    }

    #[test]
    fn a_pod_s_token_that_lives_over_an_hour_lacks_its_times_or_is_bound_to_no_pod_is_refused() {
        let pod = "system:serviceaccount:support:helpdesk";
        let from = |token| {
            VerifiedCaller::from_door(DoorClaims {
                pod: Some(token),
                actor: None,
            })
            .map(|c| c.to_string())
        };
        // The kubelet's default, and less.
        let kubelet = TokenClaims::projected(pod);
        assert_eq!(from(kubelet), Ok("pod:support/helpdesk".to_owned()));
        let ten_minutes = TokenClaims {
            exp: kubelet.iat.map(|t| t + 600),
            ..kubelet
        };
        assert!(from(ten_minutes).is_ok());
        // A second more than an hour, and a year, as `kubectl create token
        // --duration` or a long expirationSeconds gives.
        for lives in [POD_TOKEN_LONGEST_SECONDS + 1, 365 * 24 * 3600] {
            let long = TokenClaims {
                exp: kubelet.iat.map(|t| t + lives),
                ..kubelet
            };
            let refused = from(long).unwrap_err();
            assert_eq!(
                refused,
                Refusal::TokenLivesTooLong {
                    issuer: Issuer::ApiServer,
                    lives,
                    most: 3600
                }
            );
            assert_eq!(
                refused.to_string(),
                format!(
                    "the API server's token lives {lives} s from its issue, and the door takes one that lives at most 3600 s: mount a projected service account token for the door's audience in the calling pod, with the default life (expirationSeconds 3600 or less)"
                )
            );
        }
        // No pod: a token made for the account by hand.
        let unbound = TokenClaims {
            pod_bound: false,
            ..kubelet
        };
        let refused = from(unbound).unwrap_err();
        assert_eq!(refused, Refusal::NotBoundToAPod);
        assert_eq!(
            refused.to_string(),
            "the API server's token is bound to no pod, and the door takes a pod's token alone: mount a projected service account token for the door's audience in the calling pod, with the default life, and do not send a token made for an account by hand"
        );
        // No iat, or no exp.
        for token in [
            TokenClaims {
                iat: None,
                ..kubelet
            },
            TokenClaims {
                exp: None,
                ..kubelet
            },
        ] {
            let refused = from(token).unwrap_err();
            assert_eq!(
                refused,
                Refusal::TokenLifeUnknown {
                    issuer: Issuer::ApiServer
                }
            );
            assert!(refused.to_string().contains("iat and exp"), "{refused}");
        }
    }

    #[test]
    fn an_actor_s_token_is_held_to_the_life_tenir_s_rule_asks_for() {
        let actor = "actor/growth/nightly--20261120t070003-7f3a";
        let from = |token| {
            VerifiedCaller::from_door(DoorClaims {
                pod: None,
                actor: Some(token),
            })
            .map(|c| c.to_string())
        };
        let minted = TokenClaims::minted(actor);
        assert_eq!(from(minted), Ok("growth/nightly".to_owned()));
        // An actor's token is bound to its actor by its subject, not a pod.
        assert!(!minted.pod_bound);
        let long = TokenClaims {
            exp: minted.iat.map(|t| t + 3600),
            ..minted
        };
        let refused = from(long).unwrap_err();
        assert_eq!(
            refused,
            Refusal::TokenLivesTooLong {
                issuer: Issuer::Substrate,
                lives: 3600,
                most: 900
            }
        );
        assert_eq!(
            refused.to_string(),
            "Agent Substrate's token lives 3600 s from its issue, and the door takes one that lives at most 900 s: the egress rule Tenir renders for the door asks for 900 s"
        );
        assert_eq!(
            from(TokenClaims {
                iat: None,
                ..minted
            }),
            Err(Refusal::TokenLifeUnknown {
                issuer: Issuer::Substrate
            })
        );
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
