// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Why a checkpoint cannot be served, in words for the team that asked.

use std::fmt;

use super::inspect::Node;
use super::source::FILES_MAX;
use crate::draft::shown;

/// Why Tenir cannot go on with a checkpoint of the Hugging Face hub. Its text
/// says in a sentence or two what was found and what to do next. What comes from the
/// checkpoint or from the declaration is in a code span, so nothing in it
/// renders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The repository is not there, or it is private: the source answers
    /// the same for both.
    NoRepository { model: String, has_token: bool },
    /// The repository has no such branch, tag or commit.
    NoRevision { model: String, revision: String },
    /// The files are only for accounts that were given access. Tenir has no
    /// token, or the token's account has no access.
    Gated { model: String, has_token: bool },
    /// The source does not accept the token itself.
    TokenRefused { model: String },
    /// The weights are in another format, in the files `found`.
    NotSafetensors { model: String, found: Vec<String> },
    /// Loading it would run Python files of the checkpoint.
    NeedsItsCode { model: String, code: Code },
    /// Nothing is wrong with it: Tenir cannot work this out for a model that
    /// is described this way.
    Unclear { model: String, missing: Missing },
    /// The repository has more files than Tenir lists.
    TooManyFiles { model: String },
    /// The node has no GPU at all.
    NoGpu { model: String },
    /// It does not fit one node.
    DoesNotFit(Box<Short>),
    /// The longest prompt and its answer are more than the model reads.
    PromptTooLong {
        model: String,
        prompt: u64,
        answer: u64,
        reads: u64,
    },
    /// The source gave no usable answer, though it was asked again. Not the
    /// team's mistake. `detail` is for a log, and is not in the sentence.
    NoAnswer { model: String, detail: String },
    /// A file is missing, broken, or says what Tenir cannot use. `why` ends
    /// a sentence that names the file.
    Unreadable {
        model: String,
        file: String,
        why: String,
    },
}

/// What Tenir cannot work out from a checkpoint's files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Missing {
    /// How much memory the model needs.
    Memory,
    /// How long a text it reads.
    Length,
}

/// What the repository's own code is needed for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Code {
    /// To build a model of this architecture.
    Architecture(String),
    /// To read its configuration, whose model type is this when it has one.
    Configuration(Option<String>),
    /// To turn text into tokens.
    Tokenizer,
}

/// The numbers of a model that does not fit, for the most GPUs of one node
/// that it can be spread over. Its text has the few that matter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Short {
    pub model: String,
    /// The weights as they are loaded, without those that a server may leave
    /// out.
    pub weights_bytes: u64,
    /// What it takes to work in: an estimate, and so is every sum with it. A
    /// model is never refused for this part alone.
    pub working_bytes: u64,
    /// The longest request, in tokens, and what its cache takes.
    pub tokens: u64,
    pub cache_bytes: u64,
    /// The cache is counted as the least it can be.
    pub at_least: bool,
    /// The GPUs of one node, of which the model can use `gpus`.
    pub node: Node,
    pub gpus: u32,
    /// The model could be spread over more GPUs, if one node had them.
    pub more_gpus: bool,
}

impl Refusal {
    /// Asking again later can work, with nothing changed in the declaration.
    pub fn can_pass(&self) -> bool {
        matches!(self, Self::NoAnswer { .. })
    }
}

/// `n` with a comma between its thousands.
pub(super) fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut text = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

/// Tenths of a GiB.
fn gib(tenths: u128) -> String {
    format!("{}.{} GiB", tenths / 10, tenths % 10)
}

/// What is needed, rounded up, so that it never reads as less than it is.
pub(super) fn needed(bytes: u64) -> String {
    gib((u128::from(bytes) * 10).div_ceil(1 << 30))
}

/// What there is, rounded down.
fn there(bytes: u64) -> String {
    gib(u128::from(bytes) * 10 / (1 << 30))
}

impl fmt::Display for Short {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let all = self
            .weights_bytes
            .saturating_add(self.working_bytes)
            .saturating_add(self.cache_bytes);
        let has = self.node.usable(self.gpus);
        write!(
            f,
            "{} needs about {} of GPU memory{}, an estimate, to serve requests of {} tokens, and the GPUs that it can use on one node give it {}. ",
            shown(&self.model),
            needed(all),
            if self.at_least { " or more" } else { "" },
            grouped(self.tokens),
            there(has),
        )?;
        let shorter = if self.weights_bytes < has {
            "declare a shorter prompt or answer, "
        } else {
            ""
        };
        write!(
            f,
            "Choose a smaller or more compressed version of the model, {shorter}or ask ops for GPUs with more memory{}.",
            if self.more_gpus {
                " or for more of them on one node"
            } else {
                ""
            }
        )
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoRepository { model, has_token } => {
                let (cannot, ask) = if *has_token {
                    (
                        "and Tenir's token cannot see it",
                        "the token of an account that can",
                    )
                } else {
                    (
                        "and Tenir has no token to see it with",
                        "a token that can read it, in the Secret that the charter names as `checkpoints.readSecret`",
                    )
                };
                write!(
                    f,
                    "Hugging Face shows Tenir no model {}: either it does not exist, or it is private {cannot}; correct `model.source` in this pull request, or, if it is right and the model is private, ask ops to give Tenir {ask}",
                    shown(model)
                )
            }
            Self::NoRevision { model, revision } => write!(
                f,
                "{} has no revision {} on Hugging Face; use a branch, a tag or a full commit from the model's page",
                shown(model),
                shown(revision)
            ),
            Self::Gated {
                model,
                has_token: false,
            } => write!(
                f,
                "{} is open only to accounts that were given access, and Tenir has no Hugging Face token; ask for access on the model's page, then ask ops to put a token of that account in a Secret and name it in the charter as `checkpoints.readSecret`",
                shown(model)
            ),
            Self::Gated {
                model,
                has_token: true,
            } => write!(
                f,
                "{} is open only to accounts that were given access, and the account of Tenir's Hugging Face token is not one of them; ask for access on the model's page with that account, or ask ops to give Tenir a token of an account that has it",
                shown(model)
            ),
            Self::TokenRefused { model } => write!(
                f,
                "Hugging Face does not accept the token that Tenir reads {} with, which may have expired; ask ops to give Tenir a new one",
                shown(model)
            ),
            Self::NotSafetensors { model, found } => {
                write!(f, "{} ", shown(model))?;
                match found.as_slice() {
                    [] => write!(f, "has no weights that Tenir can find")?,
                    [one] => write!(f, "has its weights in {}", shown(one))?,
                    [one, rest @ ..] => {
                        write!(
                            f,
                            "has its weights in {} and {} more",
                            shown(one),
                            rest.len()
                        )?;
                        write!(f, " file{}", if rest.len() == 1 { "" } else { "s" })?;
                    }
                }
                write!(
                    f,
                    ", and Tenir serves only weights in safetensors files, which cannot hold code; choose a version of the model that has `.safetensors` files, or convert it to one"
                )
            }
            Self::NeedsItsCode { model, code } => {
                let what = match code {
                    Code::Architecture(name) => format!("for its architecture {}", shown(name)),
                    Code::Configuration(Some(name)) => {
                        format!("for its model type {}", shown(name))
                    }
                    Code::Configuration(None) => "to read its configuration".to_owned(),
                    Code::Tokenizer => "to turn text into tokens".to_owned(),
                };
                write!(
                    f,
                    "{} loads only with Python code from its own repository, {what}, and Tenir runs no code that comes with a model; choose a model that loads without it",
                    shown(model)
                )
            }
            Self::Unclear {
                model,
                missing: Missing::Memory,
            } => write!(
                f,
                "Tenir cannot work out how much memory {} needs yet; choose another model",
                shown(model)
            ),
            Self::Unclear {
                model,
                missing: Missing::Length,
            } => write!(
                f,
                "the files of {} do not say how long a text it can read, and Tenir does not serve a model without knowing it; choose another model",
                shown(model)
            ),
            Self::TooManyFiles { model } => write!(
                f,
                "{} has more than {} files, which is more than Tenir reads of a model; choose a version of the model with fewer files",
                shown(model),
                grouped(FILES_MAX as u64)
            ),
            Self::NoGpu { model } => write!(
                f,
                "{} needs a GPU, and the node that Tenir may use here has none; ask ops for a node with GPUs",
                shown(model)
            ),
            Self::DoesNotFit(short) => short.fmt(f),
            Self::PromptTooLong {
                model,
                prompt,
                answer,
                reads,
            } => write!(
                f,
                "the longest prompt of {} tokens and its answer of {} are more than the {} tokens that {} can read; declare a shorter prompt or answer, or choose a model that reads more",
                grouped(*prompt),
                grouped(*answer),
                grouped(*reads),
                shown(model)
            ),
            Self::NoAnswer { model, .. } => write!(
                f,
                "Hugging Face gave no answer about {} that Tenir can use; nothing is wrong with what you declared, and it is worth asking again in a few minutes",
                shown(model)
            ),
            Self::Unreadable { model, file, why } => write!(
                f,
                "Tenir cannot use {} of {}: {why}; check the file on the model's page, or choose another version of the model",
                shown(file),
                shown(model)
            ),
        }
    }
}

impl std::error::Error for Refusal {}
