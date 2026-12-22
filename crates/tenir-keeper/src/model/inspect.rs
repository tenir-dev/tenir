// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Reading a checkpoint, and working out whether it fits.

use super::config::{self, KvCache};
use super::refusal::{Refusal, Short};
use super::source::{File, Source, SourceError};
use super::weights;

const CONFIG: &str = "config.json";
const INDEX: &str = "model.safetensors.index.json";

/// The most of a `config.json` that Tenir reads. A quantized model's lists
/// the parts that were left alone, and takes some tens of kilobytes.
const CONFIG_BYTES_MAX: u64 = 1 << 20;
/// The most of an index that Tenir reads. It names each tensor and its file.
const INDEX_BYTES_MAX: u64 = 32 << 20;

/// How much of a GPU's memory the model server fills, out of 100: the rest is
/// left to the driver. It is vLLM's own default, and Tenir starts the server
/// with it, so that what is said of a model here is what its server does.
pub const GPU_SHARE: u64 = 92;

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
    /// There are no weights in another format beside them. Such a copy is
    /// never fetched.
    pub only_safetensors: bool,
    pub weights_bytes: u64,
    pub architecture: String,
    /// The type of each layer, when the configuration lists them.
    pub layer_types: Vec<String>,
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
    /// The tokens that fit in it, in requests of the longest length.
    /// Nothing when the model keeps no cache that grows.
    pub cache_tokens: Option<u64>,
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

/// Whether a file at the checkpoint's root holds weights in a format other
/// than safetensors.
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
    let commit = source.commit(revision).await.map_err(|e| match e {
        SourceError::NoRevision => Refusal::NoRevision {
            model: source.name().to_owned(),
            revision: revision.to_owned(),
        },
        e => refusal(source, revision, e),
    })?;
    let files = source
        .files(&commit)
        .await
        .map_err(|e| refusal(source, "list of files", e))?;
    let has = |path: &str| files.iter().any(|f| f.path == path);
    let others: Vec<String> = files
        .iter()
        .filter(|f| other_weights(&f.path))
        .map(|f| f.path.clone())
        .collect();
    let not_safetensors = |found: Vec<String>| Refusal::NotSafetensors {
        model: source.name().to_owned(),
        found,
    };
    if !has(INDEX) && whole_weights(&files).is_empty() {
        return Err(not_safetensors(others));
    }

    if !has(CONFIG) {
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
    let config = config::parse(&json).map_err(|why| unreadable(source, CONFIG, why))?;
    if config.needs_its_code {
        return Err(Refusal::NeedsItsCode {
            model: source.name().to_owned(),
            architecture: config.architecture,
        });
    }

    let (weight_files, weights_bytes) = if has(INDEX) {
        let json = source
            .read(&commit, INDEX, INDEX_BYTES_MAX)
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
            return Err(not_safetensors(pickled));
        }
        let mut stored = 0u64;
        for named in &index.files {
            let file = files.iter().find(|f| f.path == *named).ok_or_else(|| {
                unreadable(source, named, "the weights need it and it is not there")
            })?;
            stored = stored.saturating_add(file.size);
        }
        // The files hold the tensors and little else. An index that says
        // much less, or more, was not written for them.
        let bytes = index
            .total
            .filter(|total| *total <= stored && stored - total <= stored / 100)
            .unwrap_or(stored);
        (index.files.into_iter().collect(), bytes)
    } else {
        let whole = whole_weights(&files);
        let bytes = match whole.as_slice() {
            [one] => single_file(source, &commit, one).await?,
            several => several.iter().fold(0, |sum, f| f.size.saturating_add(sum)),
        };
        (whole.iter().map(|f| f.path.clone()).collect(), bytes)
    };

    Ok(Checkpoint {
        model: source.name().to_owned(),
        commit,
        weight_files,
        only_safetensors: others.is_empty(),
        weights_bytes,
        architecture: config.architecture,
        layer_types: config.layer_types,
        kv_heads: config.kv_heads,
        head_dim: config.head_dim,
        longest_context: config.longest_context,
        mtp_layers: config.mtp_layers,
        quantization: config.quantization,
        kv: config.kv,
        files,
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

/// The size of the tensors in one safetensors file, from its header.
async fn single_file(source: &impl Source, commit: &str, file: &File) -> Result<u64, Refusal> {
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
    weights::tensor_bytes(&header, file.size).map_err(broken)
}

/// The fewest GPUs of one node that hold the checkpoint and the cache of
/// one request of the longest length, and what is left for the cache there.
///
/// The model is split evenly over the GPUs, so their number is a power of
/// two that divides the KV heads. Each GPU needs its own working memory.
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
    let request = checkpoint.kv.bytes(max_model_len);

    let mut most = 0;
    for gpus in (0..u32::BITS).map(|n| 1u32 << n) {
        if gpus > node.gpus || !checkpoint.kv_heads.is_multiple_of(gpus) {
            break;
        }
        most = gpus;
        let left = node
            .usable(gpus)
            .saturating_sub(checkpoint.weights_bytes)
            .saturating_sub(WORKING_BYTES * u64::from(gpus));
        if left > 0 && left >= request {
            let tokens = u128::from(left) * u128::from(max_model_len);
            return Ok(Fit {
                gpus,
                max_model_len,
                cache_bytes: left,
                cache_tokens: tokens
                    .checked_div(request.into())
                    .map(|tokens| u64::try_from(tokens).unwrap_or(u64::MAX)),
            });
        }
    }
    Err(Refusal::DoesNotFit(Box::new(Short {
        model: checkpoint.model.clone(),
        weights_bytes: checkpoint.weights_bytes,
        working_bytes: WORKING_BYTES * u64::from(most.max(1)),
        tokens: max_model_len,
        cache_bytes: request,
        at_most: checkpoint.kv.at_most.is_some(),
        gpus: most,
        node,
    })))
}
