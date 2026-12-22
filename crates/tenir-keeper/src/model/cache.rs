// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The memory that a request takes in vLLM's KV cache, counted as vLLM
//! v0.26.0 counts it when it starts: it does not start when one request of
//! the longest length does not fit.

use super::inspect::BATCH_TOKENS;

/// The bytes of one value in the cache. vLLM keeps the cache at 16 bits
/// whatever the weights are, unless it is told otherwise.
pub(super) const VALUE_BYTES: u64 = 2;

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
    /// The layers that keep tokens, at most: one entry for the layers that
    /// keep the same.
    pub most: Vec<Kept>,
    /// The same, at least. It differs from `most` only when `unsure` says
    /// why.
    pub least: Vec<Kept>,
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
    /// The most that one request of `tokens` takes on each of `gpus` GPUs.
    pub fn most_bytes(&self, tokens: u64, gpus: u32) -> u64 {
        bytes(&self.most, tokens, gpus)
    }

    /// The least that it takes there.
    pub fn least_bytes(&self, tokens: u64, gpus: u32) -> u64 {
        bytes(&self.least, tokens, gpus)
    }

    /// Whether the model can be split over `gpus` GPUs, as far as its KV
    /// heads go.
    pub(super) fn splits(&self, gpus: u32) -> bool {
        self.most.iter().chain(&self.least).all(|k| k.splits(gpus))
    }
}

/// vLLM puts layers of different kinds in groups of one size, and fills the
/// last group of a kind with layers that are not there.
fn bytes(kept: &[Kept], tokens: u64, gpus: u32) -> u64 {
    let fewest = kept.iter().map(|k| k.layers).min().unwrap_or(0);
    let largest = kept.iter().map(|k| k.layers).max().unwrap_or(0);
    let group = if largest * 2 < fewest * 3 {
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
        let bytes = |full, last| bytes(&[kept(full, 1, None), kept(last, 1, Some(16))], 16, 1);
        // Groups of 2: the 3 count as 4.
        assert_eq!(bytes(2, 3), 2 * 160 + 4 * 320);
        // Nearly as many of each: the 5 count as 6.
        assert_eq!(bytes(5, 6), 6 * 160 + 6 * 320);
    }
}
