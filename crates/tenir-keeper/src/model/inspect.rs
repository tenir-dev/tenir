// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Reading a checkpoint, and working out whether it fits.

use std::collections::HashMap;
use std::time::Duration;

use tenir_record::model::GPU_SHARE;

use super::cache::KvCache;
use super::config::{Config, ConfigFile, Unusable};
use super::refusal::{Code, Refusal, Short};
use super::source::{File, Source, SourceError};
use super::{tokenizer, weights};

const CONFIG: &str = "config.json";
/// Where older quantized checkpoints say how they are quantized.
const QUANTIZATION: &str = "hf_quant_config.json";
const TOKENIZER: &str = "tokenizer_config.json";
pub(super) const INDEX: &str = "model.safetensors.index.json";

/// How long reading one checkpoint may take, every request together. It is a
/// matter of seconds when the hub answers.
const READ_WITHIN: Duration = Duration::from_secs(120);

/// The most of a `config.json` that Tenir reads, and of the file beside it
/// about quantization. A quantized model's lists the parts that were left
/// alone, and takes some tens of kilobytes.
const CONFIG_BYTES_MAX: u64 = 1 << 20;
/// The most of a `tokenizer_config.json` that Tenir reads. Some list every
/// special token, in a little over 1 MB.
const TOKENIZER_BYTES_MAX: u64 = 4 << 20;
/// The most of an index that Tenir reads. It names each tensor and its file,
/// and the longest of some 240 real ones is 32.2 MB: a model of 290,000
/// tensors. It is held once, as it came, and its names are not kept.
pub(super) const INDEX_BYTES_MAX: u64 = 64 << 20;

/// The most files whose header is read for the weights that a server may
/// leave out. A file past them counts as one that it leaves out whole.
const HEADERS_MAX: usize = 8;

/// The memory that a GPU needs beside the weights and the cache: about
/// 4 GiB, an estimate until a run on the GPU measures it.
pub const WORKING_BYTES: u64 = 4 << 30;

/// The longest request is rounded up to a multiple of this many tokens.
pub(super) const LENGTH_STEP: u64 = 1024;

/// What a checkpoint's files say about it.
///
/// `files` with their paths, `weight_files`, `architecture`, `layer_types`
/// and `quantization` are the checkpoint's own text, which can be anything:
/// each goes through [`crate::draft::shown`] before a person reads it.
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
    /// The same without the layers for multi-token prediction, which a server
    /// leaves out when it does not use them.
    pub least_weights_bytes: u64,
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
    /// About what is left for the cache, on all those GPUs together, after
    /// the weights and [`WORKING_BYTES`]. It is none when it fits only if
    /// less than that is enough to work in.
    pub cache_bytes: u64,
    /// The tokens that fit in it, in requests of the longest length, counted
    /// with the most that they can take. Nothing when the model keeps no
    /// cache that grows, or when `known` is false.
    pub cache_tokens: Option<u64>,
    /// One request of the longest length fits by the most that it can take,
    /// with [`WORKING_BYTES`] to work in. When it is false, it fits only if
    /// the server needs less than that, or what the files leave open is
    /// small: only a run on the GPU can tell.
    pub known: bool,
}

/// A source's error as the team reads it, about the file it was asked for.
pub(super) fn refusal(source: &impl Source, file: &str, e: SourceError) -> Refusal {
    let model = source.name().to_owned();
    let has_token = source.has_credential();
    match e {
        SourceError::NoRepository => Refusal::NoRepository { model, has_token },
        SourceError::Gated => Refusal::Gated { model, has_token },
        SourceError::CredentialRefused => Refusal::TokenRefused { model },
        SourceError::NoAnswer(detail) | SourceError::SlowDown(detail) => {
            Refusal::NoAnswer { model, detail }
        }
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
    unusable(source.name(), file, why)
}

fn unusable(model: &str, file: &str, why: impl Into<String>) -> Refusal {
    Refusal::Unreadable {
        model: model.to_owned(),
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

fn others(files: &[File]) -> impl Iterator<Item = &File> {
    files.iter().filter(|f| other_weights(&f.path))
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
    if !by_path.contains_key(INDEX) {
        // Without any, nothing more is asked for.
        chosen_weights(source.name(), &files, None)?;
    }

    let Some(listed) = by_path.get(CONFIG) else {
        return Err(unreadable(
            source,
            CONFIG,
            "it is not there, so this may be an addition to another model and not a whole one",
        ));
    };
    let json = source
        .read(&commit, listed, CONFIG_BYTES_MAX)
        .await
        .map_err(|e| refusal(source, CONFIG, e))?;
    let mut file = ConfigFile::parse(&json).map_err(|why| unreadable(source, CONFIG, why))?;
    if file.lacks_quantization()
        && let Some(listed) = by_path.get(QUANTIZATION)
    {
        let json = source
            .read(&commit, listed, CONFIG_BYTES_MAX)
            .await
            .map_err(|e| refusal(source, QUANTIZATION, e))?;
        file.add_quantization(&json)
            .map_err(|why| unreadable(source, QUANTIZATION, why))?;
    }
    let tokenizer = by_path.get(TOKENIZER).copied();
    if let Some(code) = its_code(source, &commit, &file, tokenizer).await? {
        return Err(Refusal::NeedsItsCode {
            model: model(),
            code,
        });
    }
    let config = file.read().map_err(|e| match e {
        Unusable::Broken(why) => unreadable(source, CONFIG, why),
        Unusable::Unclear(missing) => Refusal::Unclear {
            model: model(),
            missing,
        },
    })?;

    let weights = weigh(source, &commit, &files, &config).await?;
    let only_safetensors = others(&files).next().is_none();

    Ok(Checkpoint {
        model: model(),
        commit,
        weight_files: weights.files,
        only_safetensors,
        weights_bytes: weights.tensors.loaded,
        least_weights_bytes: weights.tensors.loaded.saturating_sub(weights.tensors.spare),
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
    tokenizer: Option<&File>,
) -> Result<Option<Code>, Refusal> {
    if config.needs_model_code() {
        return Ok(Some(Code::Architecture(config.architecture().to_owned())));
    }
    if config.needs_code() {
        let name = config.model_type().map(str::to_owned);
        return Ok(Some(Code::Configuration(name)));
    }
    let Some(listed) = tokenizer else {
        return Ok(None);
    };
    let json = source
        .read(commit, listed, TOKENIZER_BYTES_MAX)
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

/// The files that a checkpoint's weights are served from.
pub(super) struct Chosen<'a> {
    /// Each file, and what the index says is in it when there is one.
    pub files: Vec<(&'a File, Option<weights::Named>)>,
    /// The size of every tensor together, when the index says it.
    total: Option<u64>,
}

/// Chooses them among a checkpoint's `files`: those that its `index` names,
/// or the ones at its root when it has none. A repository may hold its
/// weights twice, so this choice is the one that is judged and fetched.
pub(super) fn chosen_weights<'a>(
    model: &str,
    files: &'a [File],
    index: Option<&[u8]>,
) -> Result<Chosen<'a>, Refusal> {
    let not_safetensors = |found| Refusal::NotSafetensors {
        model: model.to_owned(),
        found,
    };
    let Some(json) = index else {
        let whole = whole_weights(files);
        if whole.is_empty() {
            let found = others(files).map(|f| f.path.clone()).collect();
            return Err(not_safetensors(found));
        }
        return Ok(Chosen {
            files: whole.into_iter().map(|f| (f, None)).collect(),
            total: None,
        });
    };
    let index = weights::index(json).map_err(|why| unusable(model, INDEX, why))?;
    let pickled = |f: &&String| !f.ends_with(".safetensors");
    let pickled: Vec<String> = index.files.keys().filter(pickled).cloned().collect();
    if !pickled.is_empty() {
        return Err(not_safetensors(pickled));
    }
    let by_path: HashMap<&str, &File> = files.iter().map(|f| (f.path.as_str(), f)).collect();
    let mut chosen = Vec::new();
    for (path, named) in index.files {
        let file = by_path
            .get(path.as_str())
            .ok_or_else(|| unusable(model, &path, "the weights need it and it is not there"))?;
        chosen.push((*file, Some(named)));
    }
    Ok(Chosen {
        files: chosen,
        total: index.total,
    })
}

/// How large the weights of [`chosen_weights`] are.
async fn weigh(
    source: &impl Source,
    commit: &str,
    files: &[File],
    config: &Config,
) -> Result<Weights, Refusal> {
    let reading = weights::Reading {
        quantized: config.quantization.is_some(),
        layers: (config.mtp_layers > 0).then_some(config.kv.of_layers),
    };
    let index = if let Some(listed) = files.iter().find(|f| f.path == INDEX) {
        let json = source.read(commit, listed, INDEX_BYTES_MAX).await;
        Some(json.map_err(|e| refusal(source, INDEX, e))?)
    } else {
        None
    };
    let Chosen { files, total } = chosen_weights(source.name(), files, index.as_deref())?;
    drop(index);
    // Each file, and whether it may hold weights that a server leaves out.
    let spare = |named: Option<weights::Named>| match named {
        Some(named) => named.spare(reading.layers),
        None => reading.layers.is_some(),
    };
    let files: Vec<(&File, bool)> = files.iter().map(|(f, named)| (*f, spare(*named))).collect();

    // The configuration does not always say how the numbers are stored. The
    // largest file does, for all of them.
    let Some((largest, _)) = files.iter().max_by_key(|(f, _)| f.size) else {
        return Err(unreadable(source, INDEX, "it names no weights"));
    };
    let one = header(source, commit, largest, reading).await?;
    let mut tensors = one;
    if files.len() > 1 {
        // The files hold the tensors and little else. An index that says much
        // less, or more, was not written for them.
        let held = files
            .iter()
            .fold(0u64, |sum, (f, _)| sum.saturating_add(f.size));
        tensors.stored = total
            .filter(|total| *total <= held && held - total <= held / 100)
            .unwrap_or(held);
        let loaded = u128::from(tensors.stored) * u128::from(one.loaded) / u128::from(one.stored);
        tensors.loaded = u64::try_from(loaded).unwrap_or(tensors.stored);
        tensors.spare = 0;
        for (n, (file, _)) in files.iter().filter(|(_, spare)| *spare).enumerate() {
            let spare = if n < HEADERS_MAX {
                header(source, commit, file, reading).await?.spare
            } else {
                file.size
            };
            tensors.spare = tensors.spare.saturating_add(spare);
        }
    }
    Ok(Weights {
        files: files.iter().map(|(f, _)| f.path.clone()).collect(),
        tensors,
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
    reading: weights::Reading,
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
    weights::tensors(&header, file.size, reading).map_err(broken)
}

/// The fewest GPUs of one node that hold the checkpoint and the cache of
/// one request of the longest length, and what is left for the cache there.
///
/// The model is split evenly over the GPUs, so their number is a power of
/// two that divides the attention heads. KV heads can be fewer than the
/// GPUs, which then keep the same ones. Each GPU needs its own working
/// memory.
///
/// The fewest GPUs that hold the most it can take come first. The state that
/// some layers keep is not in it, so such a model is never known to fit. When
/// no number of GPUs does, the answer is the most of them that the model can
/// use, if they hold the least it can take: the weights that no server leaves
/// out and the least of the cache, with nothing to work in, since that part is
/// an estimate.
pub fn fit(checkpoint: &Checkpoint, node: Node, traffic: Traffic) -> Result<Fit, Refusal> {
    if node.gpus == 0 {
        return Err(Refusal::NoGpu {
            model: checkpoint.model.clone(),
        });
    }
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

    let kv = &checkpoint.kv;
    let splits = |gpus: u32| checkpoint.heads.is_multiple_of(gpus) && kv.splits(gpus);
    let mut gpus_used = 1;
    let mut perhaps = None;
    for gpus in (0..u32::BITS).map(|n| 1u32 << n) {
        if gpus > node.gpus || !splits(gpus) {
            break;
        }
        gpus_used = gpus;
        // On each GPU.
        let beside = |weights: u64| node.usable(1).saturating_sub(weights.div_ceil(gpus.into()));
        let left = beside(checkpoint.weights_bytes).saturating_sub(WORKING_BYTES);
        let most = kv.most_bytes(max_model_len, gpus);
        let fit = Fit {
            gpus,
            max_model_len,
            cache_bytes: left.saturating_mul(gpus.into()),
            cache_tokens: None,
            known: false,
        };
        if left > 0 && left >= most {
            if kv.state {
                return Ok(fit);
            }
            let tokens = u128::from(left) * u128::from(max_model_len);
            return Ok(Fit {
                cache_tokens: tokens
                    .checked_div(most.into())
                    .map(|tokens| u64::try_from(tokens).unwrap_or(u64::MAX)),
                known: true,
                ..fit
            });
        }
        let room = beside(checkpoint.least_weights_bytes);
        if room > 0 && room >= kv.least_bytes(max_model_len, gpus) {
            perhaps = Some(fit);
        }
    }
    perhaps.ok_or_else(|| {
        let gpus = gpus_used;
        Refusal::DoesNotFit(Box::new(Short {
            model: checkpoint.model.clone(),
            weights_bytes: checkpoint.least_weights_bytes,
            working_bytes: WORKING_BYTES * u64::from(gpus),
            tokens: max_model_len,
            cache_bytes: kv
                .least_bytes(max_model_len, gpus)
                .saturating_mul(gpus.into()),
            at_least: kv.unsure.is_some(),
            gpus,
            more_gpus: splits(gpus.saturating_mul(2)),
            node,
        }))
    })
}
