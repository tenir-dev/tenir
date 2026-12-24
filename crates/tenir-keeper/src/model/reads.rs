// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! How the keeper reads the checkpoint of a declared model: without a token
//! first, and with the one that ops keep in the charter's Secret when
//! Hugging Face asks for it. So a public model needs no Secret, and a token
//! that expired stops none.

use std::future::Future;
use std::pin::Pin;

use k8s_openapi::api::core::v1::Secret;
use tenir_record::charter::Charter;
use tenir_record::values::ModelSource;

use super::hub::NotUsable;
use super::{Checkpoint, Hub, Refusal, Source, read};
use crate::draft::shown;

/// The key of the Secret that holds the token. What downloads the model for
/// its servers reads the same one.
pub const TOKEN_KEY: &str = "HF_TOKEN";

/// A model on Hugging Face, and how to read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wanted {
    /// As `owner/model`.
    pub model: String,
    /// A branch, a tag or a commit.
    pub revision: String,
    /// The Secret that the charter names for models that ask for a sign-in.
    pub secret: Option<String>,
}

impl Wanted {
    /// The model at `source` on Hugging Face, as `charter` lets Tenir read it.
    pub fn of(source: &ModelSource, charter: &Charter) -> Self {
        let name = source.as_str().trim_start_matches("hf://");
        let secret = charter.checkpoints.as_ref();
        Self {
            model: name.split(':').next().unwrap_or(name).to_owned(),
            revision: source.revision().unwrap_or("main").to_owned(),
            secret: secret
                .and_then(|c| c.read_secret.as_ref())
                .map(ToString::to_string),
        }
    }
}

/// A checkpoint that was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub checkpoint: Checkpoint,
    /// It could be read only with the token.
    pub signed_in: bool,
}

/// Why a checkpoint was not read. Its text is for the team.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CannotRead {
    Refused(Refusal),
    /// The model asks for a sign-in, or is not there, and the Secret that
    /// the charter names gave no token.
    NoToken {
        refusal: Box<Refusal>,
        secret: String,
        /// Where Tenir reads the Secret: its own namespace.
        namespace: String,
        why: NoToken,
    },
    NotUsable(NotUsable),
}

/// Why the Secret gave no token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoToken {
    NotThere,
    NoKey,
    /// The cluster did not give it. The text is for a log.
    NotGiven(String),
}

/// Who can change what the answer rests on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cure {
    /// The team, in the workload's file.
    TheFile,
    /// The team, with a declaration of another name.
    AnotherName,
    /// Ops or the model's owner, elsewhere: Tenir looks again by itself.
    Elsewhere,
    /// The team in the file, or somebody else elsewhere: the sentence says
    /// both, and Tenir cannot tell which of them it is.
    Either,
    /// Nobody: it passes.
    Time,
}

impl Cure {
    /// Who can mend what `refusal` says, by what its sentence asks for.
    pub fn of(refusal: &Refusal) -> Self {
        match refusal {
            Refusal::NoAnswer { .. } => Self::Time,
            Refusal::Gated { .. } | Refusal::TokenRefused { .. } | Refusal::NoGpu { .. } => {
                Self::Elsewhere
            }
            Refusal::NoRepository { .. }
            | Refusal::NotSafetensors { .. }
            | Refusal::DoesNotFit(_)
            | Refusal::Unreadable { .. } => Self::Either,
            Refusal::NoRevision { .. }
            | Refusal::NeedsItsCode { .. }
            | Refusal::Unclear { .. }
            | Refusal::TooManyFiles { .. }
            | Refusal::PromptTooLong { .. } => Self::TheFile,
        }
    }
}

impl CannotRead {
    pub fn cure(&self) -> Cure {
        match self {
            Self::Refused(refusal) => Cure::of(refusal),
            Self::NoToken { refusal, .. } => Cure::of(refusal),
            Self::NotUsable(NotUsable::Token) => Cure::Elsewhere,
            Self::NotUsable(NotUsable::Client(_)) => Cure::Time,
            Self::NotUsable(NotUsable::Name(_)) => Cure::TheFile,
        }
    }

    /// What a log says of it and the team does not read.
    pub fn detail(&self) -> Option<&str> {
        match self {
            Self::Refused(Refusal::NoAnswer { detail, .. })
            | Self::NoToken {
                why: NoToken::NotGiven(detail),
                ..
            } => Some(detail),
            _ => None,
        }
    }
}

impl std::fmt::Display for CannotRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (refusal, secret, namespace, why) = match self {
            Self::Refused(refusal) => return refusal.fmt(f),
            Self::NotUsable(why) => return why.fmt(f),
            Self::NoToken {
                refusal,
                secret,
                namespace,
                why,
            } => (refusal.as_ref(), secret, namespace, why),
        };
        let secret = shown(secret);
        let (state, ask) = match why {
            NoToken::NotThere => (
                format!("is not in `{namespace}`"),
                format!("make the Secret, with the token under `{TOKEN_KEY}`"),
            ),
            NoToken::NoKey => (
                format!("holds no `{TOKEN_KEY}`"),
                format!("put the token there, under `{TOKEN_KEY}`"),
            ),
            NoToken::NotGiven(_) => (
                "could not be read".to_owned(),
                format!("check that Tenir may read it in `{namespace}`"),
            ),
        };
        match refusal {
            Refusal::Gated { model, .. } => write!(
                f,
                "{} is open only to accounts that were given access, and the Secret {secret}, which the charter names for the token of such an account, {state}; ask for access on the model's page, and ask ops to {ask}",
                shown(model)
            ),
            Refusal::NoRepository { model, .. } => write!(
                f,
                "Hugging Face shows Tenir no model {}: either it does not exist, or it is private and the Secret {secret}, which the charter names for the token to see it with, {state}; correct `model.source` in this pull request, or, if it is right and the model is private, ask ops to {ask}",
                shown(model)
            ),
            other => other.fmt(f),
        }
    }
}

pub type Reading<'a> = Pin<Box<dyn Future<Output = Result<Found, CannotRead>> + Send + 'a>>;

/// What reads a declared model's checkpoint.
pub trait Reads: Send + Sync {
    fn read<'a>(&'a self, wanted: &'a Wanted) -> Reading<'a>;
}

/// The hub, and the Secrets of the keeper's own namespace.
pub struct ClusterReads {
    pub client: kube::Client,
    pub namespace: String,
}

impl ClusterReads {
    async fn token(&self, secret: &str) -> Result<String, NoToken> {
        let secrets: kube::Api<Secret> =
            kube::Api::namespaced(self.client.clone(), &self.namespace);
        let found = secrets
            .get_opt(secret)
            .await
            .map_err(|e| NoToken::NotGiven(e.to_string()))?
            .ok_or(NoToken::NotThere)?;
        found
            .data
            .and_then(|data| data.get(TOKEN_KEY).map(|value| value.0.clone()))
            .and_then(|value| String::from_utf8(value).ok())
            .map(|token| token.trim().to_owned())
            .filter(|token| !token.is_empty())
            .ok_or(NoToken::NoKey)
    }
}

impl Reads for ClusterReads {
    fn read<'a>(&'a self, wanted: &'a Wanted) -> Reading<'a> {
        Box::pin(async move {
            let open =
                |token: Option<&str>| Hub::new(&wanted.model, token).map_err(CannotRead::NotUsable);
            read_with(wanted, &self.namespace, open, |secret| async move {
                self.token(&secret).await
            })
            .await
        })
    }
}

/// Reads `wanted` from what `open` gives for a token or none, with the token
/// that `token` finds in the Secret when the model asks for one. The Secret
/// is in `namespace`.
pub(super) async fn read_with<S, T, F>(
    wanted: &Wanted,
    namespace: &str,
    open: impl Fn(Option<&str>) -> Result<S, CannotRead>,
    token: T,
) -> Result<Found, CannotRead>
where
    S: Source,
    T: FnOnce(String) -> F,
    F: Future<Output = Result<String, NoToken>>,
{
    let refusal = match read(&open(None)?, &wanted.revision).await {
        Ok(checkpoint) => {
            return Ok(Found {
                checkpoint,
                signed_in: false,
            });
        }
        Err(refusal) => refusal,
    };
    let asks = matches!(
        refusal,
        Refusal::Gated { .. } | Refusal::NoRepository { .. }
    );
    let Some(secret) = wanted.secret.clone().filter(|_| asks) else {
        return Err(CannotRead::Refused(refusal));
    };
    let token = token(secret.clone())
        .await
        .map_err(|why| CannotRead::NoToken {
            refusal: Box::new(refusal),
            secret,
            namespace: namespace.to_owned(),
            why,
        })?;
    let checkpoint = read(&open(Some(&token))?, &wanted.revision)
        .await
        .map_err(CannotRead::Refused)?;
    Ok(Found {
        checkpoint,
        signed_in: true,
    })
}
