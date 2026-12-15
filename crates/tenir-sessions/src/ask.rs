// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the door asks the driver about a request, and the driver's verdicts.
//! The authorisation server builds an
//! [`Ask`] from the door's verified claims and the request's headers, and
//! calls [`crate::Driver::admit`], [`crate::Driver::find_session`] or
//! [`crate::Driver::open_session`] with it. Every way they can fail is an
//! [`OpenError`], whose [`OpenError::answer`] says which answer it is for.
//!
//! The rules, in the order the driver applies them:
//!
//! 1. **The route.** The candidate route is the team's scenario account's,
//!    and the scenario account calls nothing else: anyone else
//!    on the candidate route, and the scenario account on the serving route,
//!    is refused. On the candidate route the version must be one the agent's
//!    file holds.
//! 2. **The caller.** On the serving route, a caller the agent does not list
//!    in `serve.callers` is refused.
//! 3. **Per session.** A `per: session` agent needs a session name
//!    (`Tenir-Session`), and takes no tenant.
//! 4. **Per tenant.** A `per: tenant` agent takes no session name. A caller
//!    that names a tenant (`Tenir-Tenant`) must be in `serve.tenantsFrom`; a
//!    caller that names none is its own tenant and needs no `tenantsFrom`. On
//!    the candidate route the scenario account may name a tenant without
//!    being in `tenantsFrom`: a candidate's actors are its version's own and
//!    never reach a serving tenant's.
//!
//! Admission goes by the workload or the pod, whatever kind of actor of a
//! workload calls: a task's scenario run is admitted as the task, so that a
//! scenario can call the agents its task reaches. The actor it reaches does
//! not: the caller's kind goes into the session's hash
//! ([`crate::names::actor_name`]), so a proof never shares a session or a
//! tenant with real runs.

use std::fmt;

use tenir_record::Name;
use tenir_record::agent::{Caller, Per};
use tenir_substrate::ControlError;

use crate::Error;
use crate::caller::{Issuer, VerifiedCaller};
use crate::driver::Unusable;
pub use crate::names::{Kind, Route};

/// What the door asks about one request: who calls, on which route, and the
/// session or tenant it names. The server passes the request's headers as
/// they came, `None` for one that is absent.
#[derive(Debug, Clone, Copy)]
pub struct Ask<'a> {
    pub caller: &'a VerifiedCaller,
    pub route: &'a Route,
    /// `Tenir-Session`.
    pub session: Option<&'a str>,
    /// `Tenir-Tenant`.
    pub tenant: Option<&'a str>,
}

/// A request the driver admits: the actor that serves it, worked out from the
/// file alone, with no call to Substrate. The server may keep it, so that a
/// request of the same caller, route and session or tenant needs no call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Admitted {
    /// The actor's name in the team's atespace.
    pub actor: String,
    pub kind: Kind,
    /// The version a new session of this request is opened on: the one new
    /// sessions get, or the candidate route's.
    pub version: Name,
}

/// Why the driver refuses the caller: the door answers 403, with the text.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    /// The subject is not of the shape its issuer's tokens carry.
    #[error("{subject:?} is not a subject that {issuer} names a caller with")]
    NotASubject { issuer: Issuer, subject: String },
    /// An actor whose name Tenir did not make: it belongs to no workload.
    #[error(
        "actor {actor} is no workload's: Tenir names a workload's actors <workload>--<run id, scenario run, trial run or session>"
    )]
    NotAWorkload { actor: String },
    /// The door handed the driver claims under both issuers' keys: one
    /// request carries one token.
    #[error("the door handed over claims of both issuers, and a request carries one token")]
    BothIssuers,
    /// The door handed the driver an issuer's claims with no subject, or
    /// one that is not a string: a token with no `sub` names nobody.
    #[error("the door handed over claims of {issuer} with no subject")]
    NoSubject { issuer: Issuer },
    /// The token's claims lack `iat` or `exp`, so its life is not known.
    #[error(
        "{issuer}'s token does not say when it was issued and when it expires (iat and exp), and the door takes a token whose life it can bound{}",
        remedy(*issuer)
    )]
    TokenLifeUnknown { issuer: Issuer },
    /// The token lives longer than the driver takes from its issuer:
    /// [`crate::caller::POD_TOKEN_LONGEST_SECONDS`] for a pod's,
    /// [`crate::caller::ACTOR_TOKEN_LONGEST_SECONDS`] for an actor's.
    #[error(
        "{issuer}'s token lives {lives} s from its issue, and the door takes one that lives at most {most} s{}",
        remedy(*issuer)
    )]
    TokenLivesTooLong {
        issuer: Issuer,
        lives: i64,
        most: i64,
    },
    /// A token of the API server's issuer that names no pod in
    /// `kubernetes.io.pod`: made for an account by hand, not projected.
    #[error(
        "the API server's token is bound to no pod, and the door takes a pod's token alone: mount a projected service account token for the door's audience in the calling pod, with the default life, and do not send a token made for an account by hand"
    )]
    NotBoundToAPod,
    /// The door handed the driver no issuer's claims.
    #[error(
        "the door handed over no issuer's claims, and the driver admits only a verified caller"
    )]
    NoIssuer,
    /// The agent does not list the caller in `serve.callers`.
    ///
    /// Not settled here: this refusal tells a caller that the agent exists.
    /// The authorisation server's pull request decides whether the door
    /// answers an agent that does not exist the same way.
    #[error("{caller} is not among the callers of {agent}")]
    NotACaller { agent: String, caller: String },
    /// The caller names a tenant and is not in `serve.tenantsFrom`.
    #[error(
        "{caller} names a tenant of {agent} and is not among the callers it takes tenants from"
    )]
    NotATenantSource { agent: String, caller: String },
    /// The team's scenario account calls the candidate route alone.
    #[error("the team's scenario account calls {agent} on the candidate route alone")]
    ScenarioAccountServes { agent: String },
    /// The candidate route is the team's scenario account's alone.
    #[error(
        "the candidate route of {agent} is the team's scenario account's, and {caller} is not it"
    )]
    CandidateRoute { agent: String, caller: String },
    /// The team's trial account calls a draft version on trial, on its
    /// candidate route, and nothing else.
    #[error(
        "the team's trial account calls a draft version on trial alone, on its candidate route, and {agent} is not one there"
    )]
    TrialAccount { agent: String },
}

/// What a caller does about a token whose life the driver refuses.
fn remedy(issuer: Issuer) -> &'static str {
    match issuer {
        Issuer::ApiServer => {
            ": mount a projected service account token for the door's audience in the calling pod, with the default life (expirationSeconds 3600 or less)"
        }
        Issuer::Substrate => ": the egress rule Tenir renders for the door asks for 900 s",
    }
}

/// What a request lacks or has too much of for this agent: the door answers
/// 400, with the text.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BadRequest {
    /// A `per: session` agent was asked without `Tenir-Session`.
    #[error("{agent} serves one session for each caller and Tenir-Session: name the session")]
    NoSession { agent: String },
    /// A header that this agent's `per` does not take.
    #[error("{agent} serves per {per} and takes no {header}")]
    NotTaken {
        agent: String,
        per: Per,
        header: &'static str,
    },
    /// A session or tenant name that the door would not pass on.
    #[error(
        "{0:?} is not a name for a session or tenant: 1 to 64 letters, digits, '.', '_' or '-'"
    )]
    BadName(String),
}

/// Which answer a failure is for. The status beside each is what the design
/// gives the door (sections 6.3 to 6.5); the server decides the headers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// Refuse the caller: 403.
    Refuse,
    /// The request lacks a header, or has one this agent does not take: 400.
    BadRequest,
    /// The agent has `sessions.max` serving sessions: 429, with the reason.
    Full,
    /// The agent runs `atOnce` sessions, serving and candidate together,
    /// and none can make room: 503 with the reason and `Retry-After`.
    AtOnce,
    /// The candidate route names a version the agent's file does not hold, or
    /// the agent is retiring and opens no new session: 404.
    NotFound,
    /// The version cannot be used: its template could not be read or made.
    /// A request of it gets 503 with the reason and no `Retry-After`: it
    /// waits on a change of the record.
    VersionUnusable,
    /// Try again later: 503 with `Retry-After`. This replica does not hold
    /// the lease, Substrate is not reachable or answered that it is busy, or
    /// the session is between two states.
    TryLater,
    /// A fault of the driver or of Substrate's answer: 500.
    Fault,
}

impl Answer {
    pub fn status(self) -> u16 {
        match self {
            Answer::Refuse => 403,
            Answer::BadRequest => 400,
            Answer::Full => 429,
            Answer::NotFound => 404,
            Answer::VersionUnusable | Answer::TryLater | Answer::AtOnce => 503,
            Answer::Fault => 500,
        }
    }
}

/// Why the driver did not admit, find or open a session.
#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error(transparent)]
    BadRequest(#[from] BadRequest),
    /// The agent has as many serving sessions as `sessions.max`.
    #[error("{agent} has {max} sessions, which is as many as its settings allow")]
    Full { agent: String, max: u32 },
    /// The agent runs `atOnce` sessions, serving and candidate together,
    /// and none of them can be suspended to make room: each has a request in
    /// flight or a suspend under way, or the driver has led for less than
    /// the agent's answer limit.
    #[error(
        "{agent} runs as many sessions as it may at once ({at_once}, its atOnce), and none of them can be suspended now to make room: try again later"
    )]
    AtOnce { agent: String, at_once: u32 },
    /// The candidate route names a version the file does not hold.
    #[error("{agent} has no version {version}")]
    NoSuchVersion { agent: String, version: String },
    /// The agent's file carries the retire mark.
    #[error("{agent} is retiring: it opens no new session")]
    Retiring { agent: String },
    /// The version's template could not be read, or Substrate holds another
    /// under its name, or refused it.
    #[error("{agent} version {version} cannot be used: {why}")]
    VersionUnusable {
        agent: String,
        version: String,
        why: Unusable,
    },
    /// A passing condition: no lease here, Substrate unreachable or busy, a
    /// session between two states.
    #[error("try again later: {0}")]
    Later(Error),
    /// Anything else.
    #[error(transparent)]
    Fault(Error),
}

impl OpenError {
    /// The answer this failure is for.
    pub fn answer(&self) -> Answer {
        match self {
            OpenError::Refused(_) => Answer::Refuse,
            OpenError::BadRequest(_) => Answer::BadRequest,
            OpenError::Full { .. } => Answer::Full,
            OpenError::AtOnce { .. } => Answer::AtOnce,
            OpenError::NoSuchVersion { .. } | OpenError::Retiring { .. } => Answer::NotFound,
            OpenError::VersionUnusable { .. } => Answer::VersionUnusable,
            OpenError::Later(_) => Answer::TryLater,
            OpenError::Fault(_) => Answer::Fault,
        }
    }
}

impl From<Error> for OpenError {
    fn from(e: Error) -> Self {
        match e {
            Error::NotLeader { .. }
            | Error::FilesNotRead { .. }
            | Error::NotServed { .. }
            | Error::FileChanged { .. }
            | Error::Deleting { .. } => OpenError::Later(e),
            Error::Substrate(
                ControlError::Unavailable(_)
                | ControlError::Aborted(_)
                | ControlError::Timeout { .. },
            ) => OpenError::Later(e),
            Error::BadSubject(name) => OpenError::BadRequest(BadRequest::BadName(name)),
            Error::UnknownVersion { agent, version } => OpenError::NoSuchVersion { agent, version },
            Error::VersionUnusable {
                agent,
                version,
                why,
            } => OpenError::VersionUnusable {
                agent,
                version,
                why,
            },
            Error::Retiring { agent } => OpenError::Retiring { agent },
            Error::SessionsFull { agent, max } => OpenError::Full { agent, max },
            e => OpenError::Fault(e),
        }
    }
}

/// The rules of the module's text, from the file alone: which subject and
/// version the request is for, or why not.
pub(crate) fn rules<'a>(
    agent: &'a tenir_record::agent::DriverFile,
    scenario: Option<&Caller>,
    ask: &Ask<'a>,
) -> Result<(crate::names::Subject<'a>, Name), OpenError> {
    use crate::names::Subject;

    let name = || agent.agent.as_str().to_owned();
    let caller = ask.caller.caller();
    let is_scenario = scenario == Some(caller);
    // The team's trial account, beside its scenario account in the same
    // namespace: admitted on the candidate route of a file that names it
    // among its callers, as only a draft version on trial's file does, and
    // on no other route of any agent.
    let is_trial = match scenario {
        Some(Caller::Pod { namespace, .. }) => {
            *caller
                == Caller::Pod {
                    namespace: namespace.clone(),
                    account: tenir_record::agent::TRIAL_ACCOUNT.to_owned(),
                }
        }
        _ => false,
    };
    if is_trial
        && (!matches!(ask.route, Route::Candidate(_)) || !agent.settings.callers.contains(caller))
    {
        return Err(Refusal::TrialAccount { agent: name() }.into());
    }
    let version = match ask.route {
        Route::Candidate(version) => {
            if !is_scenario && !is_trial {
                return Err(Refusal::CandidateRoute {
                    agent: name(),
                    caller: caller.to_string(),
                }
                .into());
            }
            if !agent.versions.iter().any(|v| &v.version == version) {
                return Err(OpenError::NoSuchVersion {
                    agent: name(),
                    version: version.as_str().to_owned(),
                });
            }
            version.clone()
        }
        Route::Serving => {
            if is_scenario {
                return Err(Refusal::ScenarioAccountServes { agent: name() }.into());
            }
            if !agent.settings.callers.contains(caller) {
                return Err(Refusal::NotACaller {
                    agent: name(),
                    caller: caller.to_string(),
                }
                .into());
            }
            agent.settings.new_sessions.clone()
        }
    };
    let not_taken = |header| BadRequest::NotTaken {
        agent: name(),
        per: agent.settings.per,
        header,
    };
    let subject = match agent.settings.per {
        Per::Session => {
            if ask.tenant.is_some() {
                return Err(not_taken("Tenir-Tenant").into());
            }
            let session = ask
                .session
                .ok_or_else(|| BadRequest::NoSession { agent: name() })?;
            Subject::session(ask.caller, session)?
        }
        Per::Tenant => {
            if ask.session.is_some() {
                return Err(not_taken("Tenir-Session").into());
            }
            match ask.tenant {
                None => Subject::caller_as_tenant(ask.caller),
                Some(tenant) => {
                    let trusted = is_scenario && matches!(ask.route, Route::Candidate(_));
                    if !trusted && !agent.settings.tenants_from.contains(caller) {
                        return Err(Refusal::NotATenantSource {
                            agent: name(),
                            caller: caller.to_string(),
                        }
                        .into());
                    }
                    Subject::tenant(ask.caller, tenant)?
                }
            }
        }
    };
    Ok((subject, version))
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Kind::Serving => "serving",
            Kind::Candidate => "candidate",
        })
    }
}
