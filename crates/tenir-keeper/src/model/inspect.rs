// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Reading a checkpoint, and working out whether it fits.

use std::collections::HashMap;
use std::time::Duration;

use super::cache::KvCache;
use super::config::{ConfigFile, Unusable};
use super::refusal::{Code, Refusal, Short};
use super::source::{File, Source, SourceError};
use super::{tokenizer, weights};

const CONFIG: &str = "config.json";
const TOKENIZER: &str = "tokenizer_config.json";
const INDEX: &str = "model.safetensors.index.json";

/// How long reading one checkpoint may take, every request together. It is a
/// matter of seconds when the hub answers.
const READ_WITHIN: Duration = Duration::from_secs(120);

/// The most of a `config.json` that Tenir reads. A quantized model's lists
/// the parts that were left alone, and takes some tens of kilobytes.
const CONFIG_BYTES_MAX: u64 = 1 << 20;
/// The most of a `tokenizer_config.json` that Tenir reads. Some list every
/// special token, in a little over 1 MB.
const TOKENIZER_BYTES_MAX: u64 = 4 << 20;
/// The most of an index that Tenir reads. It names each tensor and its file,
/// and the longest of some 240 real ones is 32.2 MB: a model of 290,000
/// tensors.
const INDEX_BYTES_MAX: u64 = 32 << 20;

/// How much of a GPU's memory the model server fills, out of 100: the rest is
/// left to the driver. It is vLLM's own default, and Tenir starts the server
/// with it, so that what is said of a model here is what its server does.
pub const GPU_SHARE: u64 = 92;

/// The most tokens that a model server works on in one batch, for all its
/// requests together. The server has to be started with it: vLLM picks another
/// number for each kind of GPU, and the cache of some models depends on it.
pub const BATCH_TOKENS: u64 = 8_192;

/// The memory that a GPU needs beside the weights and the cache: about
/// 4 GiB, an estimate until a run on the GPU measures it.
pub const WORKING_BYTES: u64 = 4 << 30;

/// The longest request is rounded up to a multiple of this many tokens.
const LENGTH_STEP: u64 = 1024;

/// What a checkpoint's files say about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkpoint {
    pub model: String,
    /// The commit that everything here was read at.
    pub commit: String,
    /// Every file of the commit, with its size and hash.
    pub files: Vec<File>,
    /// The safetensors files that hold the weights.
    pub weight_files: Vec<String>,
    /// The checkpoint's root holds no weights in another format beside them.
    /// One in a folder is not counted: a model server does not look there.
    pub only_safetensors: bool,
    /// What the weights take when they are loaded, where numbers of 32 bits
    /// become numbers of 16.
    pub weights_bytes: u64,
    /// What they take in their files.
    pub stored_bytes: u64,
    pub architecture: String,
    /// The type of each layer, when the configuration lists them.
    pub layer_types: Vec<String>,
    /// The attention heads, which are split evenly over the GPUs.
    pub heads: u32,
    pub kv_heads: u32,
    pub head_dim: u32,
    /// The most tokens that the model reads, a prompt and its answer
    /// together.
    pub longest_context: u64,
    /// Layers that guess several tokens at a time (multi-token prediction).
    pub mtp_layers: u32,
    /// How the weights are quantized, such as `fp8`.
    pub quantization: Option<String>,
    pub kv: KvCache,
}

/// The GPUs of one node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Node {
    /// The memory of one GPU.
    pub gpu_bytes: u64,
    pub gpus: u32,
}

impl Node {
    /// What a model server can fill of `gpus` of them, all together.
    pub(super) fn usable(self, gpus: u32) -> u64 {
        let all = u128::from(self.gpu_bytes) * u128::from(gpus);
        u64::try_from(all * u128::from(GPU_SHARE) / 100).unwrap_or(u64::MAX)
    }
}

/// The longest request that the team declares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Traffic {
    pub prompt_tokens: u64,
    pub answer_tokens: u64,
}

/// How a checkpoint fits a node. Every size is an estimate from the
/// checkpoint's files: a run on the GPU measures them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fit {
    /// The fewest GPUs of one node that hold it.
    pub gpus: u32,
    /// The longest request to serve, a prompt and its answer together.
    pub max_model_len: u64,
    /// What is left for the cache, on all those GPUs together.
    pub cache_bytes: u64,
    /// The tokens that fit in it, in requests of the longest length, counted
    /// with the most that they can take. Nothing when the model keeps no
    /// cache that grows, or when `known` is false.
    pub cache_tokens: Option<u64>,
    /// One request of the longest length is known to fit. When it is false,
    /// it fits if it takes the least that it can, and not if it takes the
    /// most: only a run on the GPU can tell.
    pub known: bool,
}

/// A source's error as the team reads it, about the file it was asked for.
fn refusal(source: &impl Source, file: &str, e: SourceError) -> Refusal {
    let model = source.name().to_owned();
    let has_token = source.has_credential();
    match e {
        SourceError::NoRepository => Refusal::NoRepository { model, has_token },
        SourceError::Gated => Refusal::Gated { model, has_token },
        SourceError::CredentialRefused => Refusal::TokenRefused { model },
        SourceError::NoAnswer(detail) => Refusal::NoAnswer { model, detail },
        // The commit was there a moment ago: ask again.
        SourceError::NoRevision => Refusal::NoAnswer {
            model,
            detail: "the commit is gone".into(),
        },
        SourceError::NoFile => unreadable(source, file, "it is not there"),
        SourceError::TooManyFiles => Refusal::TooManyFiles { model },
        SourceError::TooLarge => unreadable(source, file, "it is larger than any Tenir reads"),
    }
}

fn unreadable(source: &impl Source, file: &str, why: impl Into<String>) -> Refusal {
    Refusal::Unreadable {
        model: source.name().to_owned(),
        file: file.to_owned(),
        why: why.into(),
    }
}

/// Whether this is a file at the checkpoint's root with weights in a format
/// other than safetensors.
fn other_weights(path: &str) -> bool {
    // A trainer's own settings are pickled too, and are no weights.
    !path.contains('/')
        && path != "training_args.bin"
        && path.rsplit_once('.').is_some_and(|(_, kind)| {
            matches!(
                kind,
                "bin" | "pt" | "pth" | "ckpt" | "h5" | "msgpack" | "gguf" | "onnx"
            )
        })
}

/// Reads the checkpoint at `revision`: its commit, its files, and what they
/// say. It fetches no weights.
pub async fn read(source: &impl Source, revision: &str) -> Result<Checkpoint, Refusal> {
    // No branch, tag or commit has these in its name.
    if revision.contains(|c: char| c.is_whitespace() || c.is_control()) {
        return Err(Refusal::NoRevision {
            model: source.name().to_owned(),
            revision: revision.to_owned(),
        });
    }
    tokio::time::timeout(READ_WITHIN, read_all(source, revision))
        .await
        .unwrap_or_else(|_| {
            Err(Refusal::NoAnswer {
                model: source.name().to_owned(),
                detail: format!("not read within {} seconds", READ_WITHIN.as_secs()),
            })
        })
}

async fn read_all(source: &impl Source, revision: &str) -> Result<Checkpoint, Refusal> {
    let model = || source.name().to_owned();
    let commit = source.commit(revision).await.map_err(|e| match e {
        SourceError::NoRevision => Refusal::NoRevision {
            model: model(),
            revision: revision.to_owned(),
        },
        e => refusal(source, revision, e),
    })?;
    let files = source
        .files(&commit)
        .await
        .map_err(|e| refusal(source, "list of files", e))?;
    let by_path: HashMap<&str, &File> = files.iter().map(|f| (f.path.as_str(), f)).collect();
    let others: Vec<String> = files
        .iter()
        .filter(|f| other_weights(&f.path))
        .map(|f| f.path.clone())
        .collect();
    let whole = whole_weights(&files);
    if !by_path.contains_key(INDEX) && whole.is_empty() {
        return Err(Refusal::NotSafetensors {
            model: model(),
            found: others,
        });
    }

    if !by_path.contains_key(CONFIG) {
        return Err(unreadable(
            source,
            CONFIG,
            "it is not there, so this may be an addition to another model and not a whole one",
        ));
    }
    let json = source
        .read(&commit, CONFIG, CONFIG_BYTES_MAX)
        .await
        .map_err(|e| refusal(source, CONFIG, e))?;
    let file = ConfigFile::parse(&json).map_err(|why| unreadable(source, CONFIG, why))?;
    let has_tokenizer = by_path.contains_key(TOKENIZER);
    if let Some(code) = its_code(source, &commit, &file, has_tokenizer).await? {
        return Err(Refusal::NeedsItsCode {
            model: model(),
            code,
        });
    }
    let config = file.read().map_err(|e| match e {
        Unusable::Broken(why) => unreadable(source, CONFIG, why),
        Unusable::Unclear => Refusal::Unclear { model: model() },
    })?;

    let weights = if by_path.contains_key(INDEX) {
        let quantized = config.quantization.is_some();
        indexed(source, &commit, &by_path, quantized).await?
    } else {
        let tensors = match whole.as_slice() {
            [one] => header(source, &commit, one).await?,
            several => {
                let stored = several.iter().fold(0, |sum, f| f.size.saturating_add(sum));
                weights::Tensors {
                    stored,
                    loaded: stored,
                }
            }
        };
        let files = whole.iter().map(|f| f.path.clone()).collect();
        Weights { files, tensors }
    };

    Ok(Checkpoint {
        model: model(),
        commit,
        weight_files: weights.files,
        only_safetensors: others.is_empty(),
        weights_bytes: weights.tensors.loaded,
        stored_bytes: weights.tensors.stored,
        architecture: file.architecture().to_owned(),
        layer_types: config.layer_types,
        heads: config.heads,
        kv_heads: config.kv_heads,
        head_dim: config.head_dim,
        longest_context: config.longest_context,
        mtp_layers: config.mtp_layers,
        quantization: config.quantization,
        kv: config.kv,
        files,
    })
}

/// What the repository's own code is needed for, if it is.
async fn its_code(
    source: &impl Source,
    commit: &str,
    config: &ConfigFile,
    has_tokenizer: bool,
) -> Result<Option<Code>, Refusal> {
    if config.needs_model_code() {
        return Ok(Some(Code::Architecture(config.architecture().to_owned())));
    }
    if config.needs_code() {
        let name = config.model_type().map(str::to_owned);
        return Ok(Some(Code::Configuration(name)));
    }
    if !has_tokenizer {
        return Ok(None);
    }
    let json = source
        .read(commit, TOKENIZER, TOKENIZER_BYTES_MAX)
        .await
        .map_err(|e| refusal(source, TOKENIZER, e))?;
    let needed = tokenizer::needs_code(&json, config.model_type())
        .map_err(|why| unreadable(source, TOKENIZER, why))?;
    Ok(needed.then_some(Code::Tokenizer))
}

/// The files that hold the weights, and their size.
struct Weights {
    files: Vec<String>,
    tensors: weights::Tensors,
}

/// The weights that the index names.
async fn indexed(
    source: &impl Source,
    commit: &str,
    by_path: &HashMap<&str, &File>,
    quantized: bool,
) -> Result<Weights, Refusal> {
    let json = source
        .read(commit, INDEX, INDEX_BYTES_MAX)
        .await
        .map_err(|e| refusal(source, INDEX, e))?;
    let index = weights::index(&json).map_err(|why| unreadable(source, INDEX, why))?;
    let pickled: Vec<String> = index
        .files
        .iter()
        .filter(|f| !f.ends_with(".safetensors"))
        .cloned()
        .collect();
    if !pickled.is_empty() {
        return Err(Refusal::NotSafetensors {
            model: source.name().to_owned(),
            found: pickled,
        });
    }
    let mut held = 0u64;
    let mut largest: Option<&File> = None;
    for named in &index.files {
        let file = *by_path
            .get(named.as_str())
            .ok_or_else(|| unreadable(source, named, "the weights need it and it is not there"))?;
        held = held.saturating_add(file.size);
        if largest.is_none_or(|l| l.size < file.size) {
            largest = Some(file);
        }
    }
    // The files hold the tensors and little else. An index that says much
    // less, or more, was not written for them.
    let stored = index
        .total
        .filter(|total| *total <= held && held - total <= held / 100)
        .unwrap_or(held);
    // The configuration does not always say how the numbers are stored. The
    // largest file does, for all of them. Weights that are quantized are
    // loaded as they are.
    let loaded = match largest {
        Some(file) if !quantized => {
            let one = header(source, commit, file).await?;
            let loaded = u128::from(stored) * u128::from(one.loaded) / u128::from(one.stored);
            u64::try_from(loaded).unwrap_or(stored)
        }
        _ => stored,
    };
    Ok(Weights {
        files: index.files.into_iter().collect(),
        tensors: weights::Tensors { stored, loaded },
    })
}

/// The safetensors files at the root, for a checkpoint without an index.
/// Mistral's own copy of the same weights, `consolidated`, counts only when
/// it is the only one.
fn whole_weights(files: &[File]) -> Vec<&File> {
    let mut all: Vec<&File> = files
        .iter()
        .filter(|f| f.path.ends_with(".safetensors") && !f.path.contains('/'))
        .collect();
    if all.iter().any(|f| !f.path.starts_with("consolidated")) {
        all.retain(|f| !f.path.starts_with("consolidated"));
    }
    all
}

/// The size of the tensors in one safetensors file, from its header. It is
/// never zero.
async fn header(
    source: &impl Source,
    commit: &str,
    file: &File,
) -> Result<weights::Tensors, Refusal> {
    let path = &file.path;
    let broken = |why: String| unreadable(source, path, why);
    let lost = |e| refusal(source, path, e);
    if file.size < weights::LENGTH_BYTES {
        return Err(broken("it is too short for a safetensors file".into()));
    }
    let first = source
        .range(commit, path, 0, weights::LENGTH_BYTES)
        .await
        .map_err(lost)?;
    let len = weights::header_len(&first, file.size).map_err(broken)?;
    let header = source
        .range(commit, path, weights::LENGTH_BYTES, len)
        .await
        .map_err(lost)?;
    weights::tensors(&header, file.size).map_err(broken)
}

/// The fewest GPUs of one node that hold the checkpoint and the cache of
/// one request of the longest length, and what is left for the cache there.
///
/// The model is split evenly over the GPUs, so their number is a power of
/// two that divides the attention heads. KV heads can be fewer than the
/// GPUs, which then keep the same ones. Each GPU needs its own working
/// memory.
///
/// When the files leave open how much the cache takes, a number of GPUs that
/// holds the most it can take is chosen first. When there is none, the
/// answer is the most GPUs that the model can use, if they hold the least it
/// can take.
pub fn fit(checkpoint: &Checkpoint, node: Node, traffic: Traffic) -> Result<Fit, Refusal> {
    let longest = traffic.prompt_tokens.saturating_add(traffic.answer_tokens);
    if longest > checkpoint.longest_context {
        return Err(Refusal::PromptTooLong {
            model: checkpoint.model.clone(),
            prompt: traffic.prompt_tokens,
            answer: traffic.answer_tokens,
            reads: checkpoint.longest_context,
        });
    }
    let max_model_len = longest
        .max(1)
        .next_multiple_of(LENGTH_STEP)
        .min(checkpoint.longest_context);

    let mut gpus_used = 0;
    let mut perhaps = None;
    for gpus in (0..u32::BITS).map(|n| 1u32 << n) {
        if gpus > node.gpus || !checkpoint.heads.is_multiple_of(gpus) || !checkpoint.kv.splits(gpus)
        {
            break;
        }
        gpus_used = gpus;
        // On each GPU.
        let left = node
            .usable(1)
            .saturating_sub(checkpoint.weights_bytes.div_ceil(gpus.into()))
            .saturating_sub(WORKING_BYTES);
        let most = checkpoint.kv.most_bytes(max_model_len, gpus);
        let fit = Fit {
            gpus,
            max_model_len,
            cache_bytes: left.saturating_mul(gpus.into()),
            cache_tokens: None,
            known: false,
        };
        if left > 0 && left >= most {
            let tokens = u128::from(left) * u128::from(max_model_len);
            return Ok(Fit {
                cache_tokens: tokens
                    .checked_div(most.into())
                    .map(|tokens| u64::try_from(tokens).unwrap_or(u64::MAX)),
                known: true,
                ..fit
            });
        }
        if left > 0 && left >= checkpoint.kv.least_bytes(max_model_len, gpus) {
            perhaps = Some(fit);
        }
    }
    perhaps.ok_or_else(|| {
        let gpus = gpus_used.max(1);
        Refusal::DoesNotFit(Box::new(Short {
            model: checkpoint.model.clone(),
            weights_bytes: checkpoint.weights_bytes,
            stored_bytes: checkpoint.stored_bytes,
            working_bytes: WORKING_BYTES * u64::from(gpus),
            tokens: max_model_len,
            cache_bytes: checkpoint
                .kv
                .least_bytes(max_model_len, gpus)
                .saturating_mul(gpus.into()),
            at_least: checkpoint.kv.unsure.is_some(),
            gpus: gpus_used,
            node,
        }))
    })
}
