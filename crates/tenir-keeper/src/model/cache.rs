// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The memory that a request's tokens take in vLLM's KV cache, counted as
//! vLLM v0.26.0 counts it when it starts: it does not start when one request
//! of the longest length does not fit.
//!
//! A layer that keeps a state instead of tokens takes room in the same cache:
//! a page or two for each request, of a size that the server settles when it
//! starts. That room is not counted here, and [`KvCache::state`] says so.

use std::fmt;

use tenir_record::model::BATCH_TOKENS;

/// The type of the cache's numbers. Tenir leaves the choice to the server
/// (`auto`), which takes the type that the checkpoint declares, and 16 bits
/// when it declares none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheType {
    Bits16,
    Fp8,
    /// 4 bits for each number, and 8 for each 16 of them.
    Nvfp4,
}

impl CacheType {
    /// What so many numbers side by side take.
    pub(super) fn bytes(self, numbers: u64) -> u64 {
        match self {
            Self::Bits16 => 2 * numbers,
            Self::Fp8 => numbers,
            Self::Nvfp4 => numbers / 2 + numbers / 16,
        }
    }
}

impl fmt::Display for CacheType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Bits16 => "16 bits",
            Self::Fp8 => "FP8",
            Self::Nvfp4 => "NVFP4",
        })
    }
}

/// The tokens of one block, the least that the cache gives out.
const BLOCK_TOKENS: u64 = 16;

/// The batches that vLLM has under way at a time. A layer that keeps the
/// last tokens lets go of older ones only when a batch is done.
const BATCHES: u64 = 2;

/// The memory that a request's tokens take in the KV cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KvCache {
    /// How many layers the model has.
    pub of_layers: u32,
    /// The type of its numbers, or nothing when Tenir cannot tell it.
    pub of_type: Option<CacheType>,
    /// The layers that keep tokens, at most: one entry for the layers that
    /// keep the same.
    pub most: Vec<Kept>,
    /// The same, at least. It differs from `most` only when `unsure` says
    /// why.
    pub least: Vec<Kept>,
    /// Some layers keep a state for each request, or may keep one. It is not
    /// in `most`, so what the whole cache takes is not known.
    pub state: bool,
    /// What the files do not say about the cache.
    pub unsure: Option<String>,
}

/// Layers that keep the same of each token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kept {
    pub layers: u32,
    /// The KV heads of one layer, which are split over the GPUs.
    pub heads: u32,
    /// What each head keeps of a token.
    pub head_bytes: u64,
    /// How many of a request's last tokens they keep, when it is not all of
    /// them.
    pub last: Option<u64>,
}

impl Kept {
    /// The bytes that each token takes on each of `gpus` GPUs. A GPU has at
    /// least one head: with more GPUs than heads, several keep the same one.
    pub fn bytes_per_token(&self, gpus: u32) -> u64 {
        self.per_layer(gpus).saturating_mul(self.layers.into())
    }

    fn per_layer(&self, gpus: u32) -> u64 {
        let heads = (self.heads / gpus.max(1)).max(1);
        self.head_bytes.saturating_mul(heads.into())
    }

    /// The tokens that a layer sets memory aside for, for one request.
    fn tokens(&self, request: u64) -> u64 {
        let Some(last) = self.last else {
            return request.next_multiple_of(BLOCK_TOKENS);
        };
        let kept = last
            .saturating_sub(1)
            .saturating_add(BATCHES * BATCH_TOKENS)
            .min(request);
        // The first of them can lie anywhere in its block.
        kept.next_multiple_of(BLOCK_TOKENS) + BLOCK_TOKENS
    }

    /// Whether the model can be split over `gpus` GPUs, as far as these
    /// layers go.
    fn splits(&self, gpus: u32) -> bool {
        self.heads.is_multiple_of(gpus) || gpus.is_multiple_of(self.heads)
    }
}

impl KvCache {
    /// The most that one request of `tokens` takes on each of `gpus` GPUs,
    /// without the state that some layers keep.
    pub fn most_bytes(&self, tokens: u64, gpus: u32) -> u64 {
        bytes(&self.most, tokens, gpus, true).max(self.least_bytes(tokens, gpus))
    }

    /// The least that it takes there.
    pub fn least_bytes(&self, tokens: u64, gpus: u32) -> u64 {
        // How the layers are grouped is known only when each one's kind is.
        bytes(&self.least, tokens, gpus, self.unsure.is_none())
    }

    /// Whether the model can be split over `gpus` GPUs, as far as its KV
    /// heads go.
    pub(super) fn splits(&self, gpus: u32) -> bool {
        self.most.iter().chain(&self.least).all(|k| k.splits(gpus))
    }
}

/// vLLM puts layers of different kinds in groups of one size, and fills the
/// last group of a kind with layers that are not there: `grouped` counts them.
fn bytes(kept: &[Kept], tokens: u64, gpus: u32, grouped: bool) -> u64 {
    let fewest = kept.iter().map(|k| k.layers).min().unwrap_or(0);
    let largest = kept.iter().map(|k| k.layers).max().unwrap_or(0);
    let group = if !grouped {
        1
    } else if largest * 2 < fewest * 3 {
        largest
    } else {
        fewest
    };
    kept.iter().fold(0, |sum, k| {
        let layers = k.layers.next_multiple_of(group.max(1));
        let bytes = k
            .per_layer(gpus)
            .saturating_mul(layers.into())
            .saturating_mul(k.tokens(tokens));
        bytes.saturating_add(sum)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept(layers: u32, heads: u32, last: Option<u64>) -> Kept {
        Kept {
            layers,
            heads,
            head_bytes: 10,
            last,
        }
    }

    #[test]
    fn heads_are_split_over_the_gpus_until_each_has_one() {
        let k = kept(3, 2, None);
        let bytes: Vec<_> = [1, 2, 4, 8].map(|gpus| k.bytes_per_token(gpus)).into();
        assert_eq!(bytes, [60, 30, 30, 30]);
        assert!(k.splits(8) && !k.splits(3));
        // Six heads go on two GPUs, and not on four.
        assert!(kept(3, 6, None).splits(2) && !kept(3, 6, None).splits(4));
    }

    #[test]
    fn the_last_tokens_come_with_two_batches_and_a_block() {
        let k = kept(1, 1, Some(1024));
        assert_eq!(k.tokens(1024), 1024 + 16);
        assert_eq!(k.tokens(131_072), 17_408 + 16);
        assert_eq!(kept(1, 1, None).tokens(100), 112);
    }

    #[test]
    fn layers_that_are_not_there_fill_the_last_group() {
        let layers = |full, last| [kept(full, 1, None), kept(last, 1, Some(16))];
        let bytes = |full, last| bytes(&layers(full, last), 16, 1, true);
        // Groups of 2: the 3 count as 4.
        assert_eq!(bytes(2, 3), 2 * 160 + 4 * 320);
        // Nearly as many of each: the 5 count as 6.
        assert_eq!(bytes(5, 6), 6 * 160 + 6 * 320);
        // They are no part of the least when a layer's kind is not known.
        let mut kv = KvCache {
            of_layers: 5,
            of_type: Some(CacheType::Bits16),
            most: layers(2, 3).into(),
            least: layers(2, 3).into(),
            state: false,
            unsure: None,
        };
        assert_eq!(kv.least_bytes(16, 1), 2 * 160 + 4 * 320);
        kv.unsure = Some("x".into());
        assert_eq!(kv.least_bytes(16, 1), 2 * 160 + 3 * 320);
        // The most is never under the least.
        kv.most.clear();
        assert_eq!(kv.most_bytes(16, 1), kv.least_bytes(16, 1));
    }
}
