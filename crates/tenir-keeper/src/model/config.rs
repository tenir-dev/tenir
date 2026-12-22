// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a checkpoint's `config.json` says of the model.

use serde_json::{Map, Value};

use super::architectures;
use crate::draft::shown;

/// The bytes of one value in the cache. vLLM keeps the cache at 16 bits
/// whatever the weights are, unless it is told otherwise.
const VALUE_BYTES: u64 = 2;

/// The memory that a request's tokens take in the KV cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KvCache {
    /// The bytes that each token adds, for as long as its request lasts.
    pub bytes_per_token: u64,
    /// How many layers keep every token.
    pub layers: u32,
    /// How many layers the model has.
    pub of_layers: u32,
    /// The layers that keep only a request's last tokens, if there are any.
    pub recent: Option<Recent>,
    /// Why the numbers above are the most it can be, when the files do not
    /// say which layers keep a cache.
    pub at_most: Option<String>,
}

/// Layers that keep only a request's last tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recent {
    pub layers: u32,
    /// How many tokens they keep.
    pub tokens: u64,
    /// The bytes that each of those tokens adds.
    pub bytes_per_token: u64,
}

impl KvCache {
    /// The bytes that one request of `tokens` takes.
    pub fn bytes(&self, tokens: u64) -> u64 {
        let recent = self.recent.as_ref().map_or(0, |r| {
            r.bytes_per_token.saturating_mul(tokens.min(r.tokens))
        });
        self.bytes_per_token
            .saturating_mul(tokens)
            .saturating_add(recent)
    }
}

/// What Tenir reads of a `config.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Config {
    pub architecture: String,
    /// Loading it runs Python files of the checkpoint.
    pub needs_its_code: bool,
    /// The type of each layer, when the file lists them.
    pub layer_types: Vec<String>,
    pub kv_heads: u32,
    pub head_dim: u32,
    pub longest_context: u64,
    pub mtp_layers: u32,
    pub quantization: Option<String>,
    pub kv: KvCache,
}

/// What a layer keeps of a request in the KV cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Keeps {
    EveryToken,
    LastTokens,
    /// A state of one size, whatever the request's length.
    NoToken,
}

/// The layer types that Transformers defines, as far as their names say
/// what they keep.
fn keeps(layer_type: &str) -> Option<Keeps> {
    match layer_type {
        // A hybrid layer has a state and attention side by side.
        "full_attention" | "attention" | "hybrid" => Some(Keeps::EveryToken),
        "sliding_attention" => Some(Keeps::LastTokens),
        "linear_attention" | "mamba" | "conv" | "moe" => Some(Keeps::NoToken),
        _ => None,
    }
}

/// Settings that only a model has whose layers are not all alike. Seen
/// without a list of the layers' types, they say that some layers keep less
/// than the whole request, and not which.
const MIXED: &[&str] = &[
    "attn_layer",
    "conv_",
    "full_att",
    "hybrid",
    "linear_",
    "mamba",
    "ssm_",
];

/// The model's settings: those of its text part first, when they are apart.
struct Settings<'a> {
    text: Option<&'a Map<String, Value>>,
    all: &'a Map<String, Value>,
}

impl<'a> Settings<'a> {
    fn get(&self, name: &str) -> Option<&'a Value> {
        let set = |of: &'a Map<String, Value>| of.get(name).filter(|v| !v.is_null());
        self.text.and_then(set).or_else(|| set(self.all))
    }

    /// The first of `names` that is set, as a whole number.
    fn number(&self, names: &[&str]) -> Result<Option<u32>, String> {
        let Some((name, value)) = names.iter().find_map(|n| Some((*n, self.get(n)?))) else {
            return Ok(None);
        };
        value
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| format!("its `{name}` is not a number Tenir can use"))
    }

    /// [`Self::number`], when it has to be there and above zero. `what` says
    /// what the number is.
    fn needed(&self, names: &[&str], what: &str) -> Result<u32, String> {
        self.number(names)?
            .filter(|n| *n > 0)
            .ok_or_else(|| format!("it does not say {what}"))
    }

    fn text_part(&self) -> &'a Map<String, Value> {
        self.text.unwrap_or(self.all)
    }
}

/// Reads a `config.json`. The error says what is wrong with the file, as the
/// end of a sentence that names it.
pub(super) fn parse(json: &[u8]) -> Result<Config, String> {
    let all: Map<String, Value> = serde_json::from_slice(json)
        .map_err(|_| "it is not a JSON object, as a model's configuration is".to_owned())?;
    let settings = Settings {
        text: all.get("text_config").and_then(Value::as_object),
        all: &all,
    };

    let architectures: Vec<&str> = all
        .get("architectures")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let architecture = *architectures
        .first()
        .ok_or_else(|| "it does not name the model's architecture".to_owned())?;
    let brings_code = settings
        .get("auto_map")
        .and_then(Value::as_object)
        .is_some_and(|map| !map.is_empty());

    let layers = settings.needed(
        &["num_hidden_layers", "n_layer", "n_layers", "num_layers"],
        "how many layers the model has",
    )?;
    let heads = settings.needed(
        &["num_attention_heads", "n_head", "n_heads"],
        "how many attention heads the model has",
    )?;
    // A model that names no number of KV heads has one for each head.
    let kv_heads = match settings.number(&["num_key_value_heads"])? {
        None => heads,
        Some(0) => return Err("it says that the model has no KV heads".into()),
        Some(n) => n,
    };
    let head_dim = match settings.number(&["head_dim"])?.filter(|n| *n > 0) {
        Some(n) => n,
        None => {
            let size = settings.needed(
                &["hidden_size", "n_embd", "d_model"],
                "how large the model's attention heads are",
            )?;
            size.div_ceil(heads)
        }
    };
    let longest_context = settings.needed(
        &[
            "max_position_embeddings",
            "n_positions",
            "max_seq_len",
            "seq_length",
            "max_sequence_length",
            "model_max_length",
        ],
        "how many tokens the model can read",
    )?;
    let mtp_layers = settings
        .number(&["mtp_num_hidden_layers", "num_nextn_predict_layers"])?
        .unwrap_or(0);
    let layer_types = layer_types(&settings, layers)?;
    let kv = kv_cache(&settings, &layer_types, layers, kv_heads, head_dim)?;

    Ok(Config {
        architecture: architecture.to_owned(),
        needs_its_code: brings_code && !architectures.iter().all(|a| architectures::known(a)),
        layer_types,
        kv_heads,
        head_dim,
        longest_context: longest_context.into(),
        mtp_layers,
        quantization: settings
            .get("quantization_config")
            .and_then(|q| q.get("quant_method"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        kv,
    })
}

/// The type of each of the model's `layers`, or nothing when the file does
/// not list them. Some files list the MTP layers too, at the end.
fn layer_types(settings: &Settings<'_>, layers: u32) -> Result<Vec<String>, String> {
    let Some(listed) = settings.get("layer_types") else {
        return Ok(Vec::new());
    };
    let mut types: Vec<String> = listed
        .as_array()
        .and_then(|types| {
            types
                .iter()
                .map(|t| t.as_str().map(str::to_owned))
                .collect()
        })
        .ok_or_else(|| "its `layer_types` is not a list of names".to_owned())?;
    if types.len() < layers as usize {
        return Err(format!(
            "it says that the model has {layers} layers, and describes {} of them",
            types.len()
        ));
    }
    types.truncate(layers as usize);
    Ok(types)
}

fn kv_cache(
    settings: &Settings<'_>,
    layer_types: &[String],
    layers: u32,
    kv_heads: u32,
    head_dim: u32,
) -> Result<KvCache, String> {
    // A key and a value for each head.
    let layer = 2 * VALUE_BYTES * u64::from(kv_heads);
    let bytes = |layers: u32| {
        layer
            .checked_mul(head_dim.into())
            .and_then(|b| b.checked_mul(layers.into()))
            .ok_or_else(|| "its numbers are too large for any model".to_owned())
    };
    let window = match settings.get("use_sliding_window") {
        Some(Value::Bool(false)) => None,
        _ => settings.number(&["sliding_window"])?.filter(|n| *n > 0),
    };

    let mut unknown: Vec<&str> = Vec::new();
    let (mut every, mut last) = (0, 0);
    for name in layer_types {
        match (keeps(name), window) {
            (Some(Keeps::NoToken), _) => {}
            (Some(Keeps::LastTokens), Some(_)) => last += 1,
            (Some(Keeps::EveryToken), _) => every += 1,
            (None, _) | (Some(Keeps::LastTokens), None) => {
                every += 1;
                if !unknown.contains(&name.as_str()) {
                    unknown.push(name);
                }
            }
        }
    }
    let mut at_most = (!unknown.is_empty()).then(|| {
        let names: Vec<_> = unknown.iter().take(3).map(|n| shown(n)).collect();
        format!(
            "Tenir does not know how much its layers of type {} keep",
            names.join(", ")
        )
    });
    if layer_types.is_empty() {
        every = layers;
        let mixed = settings
            .text_part()
            .keys()
            .any(|k| MIXED.iter().any(|start| k.starts_with(start)));
        if mixed || window.is_some() {
            at_most =
                Some("its configuration does not say which layers keep the whole request".into());
        }
    }
    if settings.get("kv_lora_rank").is_some() {
        at_most = Some("it compresses its cache in a way Tenir does not count".into());
    }

    Ok(KvCache {
        bytes_per_token: bytes(every)?,
        layers: every,
        of_layers: layers,
        recent: match window {
            Some(tokens) if last > 0 => Some(Recent {
                layers: last,
                tokens: tokens.into(),
                bytes_per_token: bytes(last)?,
            }),
            _ => None,
        },
        at_most,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read(config: Value) -> Result<Config, String> {
        parse(config.to_string().as_bytes())
    }

    /// A small model of 4 layers, with `more` set over it.
    fn small(more: Value) -> Value {
        let mut config = json!({
            "architectures": ["LlamaForCausalLM"],
            "num_hidden_layers": 4,
            "num_attention_heads": 8,
            "num_key_value_heads": 2,
            "hidden_size": 512,
            "max_position_embeddings": 4096,
        });
        let more = more.as_object().unwrap().clone();
        config.as_object_mut().unwrap().extend(more);
        config
    }

    /// The bytes of one token in one layer of the small model.
    const LAYER: u64 = 2 * 2 * 64 * 2;

    #[test]
    fn a_plain_model_keeps_a_cache_in_every_layer() {
        let kv = read(small(json!({}))).unwrap().kv;
        assert_eq!((kv.bytes_per_token, kv.layers), (4 * LAYER, 4));
        assert_eq!((kv.recent, kv.at_most), (None, None));
    }

    #[test]
    fn a_layer_type_tenir_does_not_know_counts_in_full_and_is_named() {
        let kv = read(small(json!({
            "layer_types": ["full_attention", "linear_attention", "wave`mixing", "wave`mixing"],
        })))
        .unwrap()
        .kv;
        assert_eq!((kv.bytes_per_token, kv.layers), (3 * LAYER, 3));
        assert_eq!(
            kv.at_most.unwrap(),
            "Tenir does not know how much its layers of type `wave'mixing` keep"
        );
    }

    #[test]
    fn layers_that_keep_the_last_tokens_stop_growing() {
        let types = json!([
            "sliding_attention",
            "sliding_attention",
            "sliding_attention",
            "full_attention"
        ]);
        let kv = read(small(
            json!({ "layer_types": types, "sliding_window": 128 }),
        ))
        .unwrap()
        .kv;
        assert_eq!(kv.at_most, None);
        assert_eq!(kv.bytes(100), 100 * 4 * LAYER);
        assert_eq!(kv.bytes(1000), 1000 * LAYER + 128 * 3 * LAYER);
        // Without the number of tokens they keep, they count in full.
        let kv = read(small(json!({ "layer_types": types }))).unwrap().kv;
        assert_eq!((kv.layers, kv.recent.is_none()), (4, true));
        assert!(kv.at_most.is_some());
    }

    #[test]
    fn a_mixed_model_that_does_not_list_its_layers_is_an_upper_bound() {
        for more in [
            json!({ "full_attention_interval": 4 }),
            json!({ "mamba_d_state": 16 }),
            json!({ "full_attn_idxs": [1] }),
            json!({ "sliding_window": 1024 }),
            json!({ "kv_lora_rank": 512 }),
        ] {
            let kv = read(small(more.clone())).unwrap().kv;
            assert_eq!(kv.layers, 4, "{more}");
            assert!(kv.at_most.is_some(), "{more}");
        }
        let off = json!({ "sliding_window": 1024, "use_sliding_window": false });
        assert_eq!(read(small(off)).unwrap().kv.at_most, None);
    }

    #[test]
    fn only_code_that_is_needed_counts() {
        let map = json!({ "AutoModelForCausalLM": "modeling_x.X" });
        let known = read(small(json!({ "auto_map": map }))).unwrap();
        assert!(!known.needs_its_code);
        let own = small(json!({ "auto_map": map, "architectures": ["XForCausalLM"] }));
        assert!(read(own).unwrap().needs_its_code);
        // An architecture Tenir has not heard of, and no code: vLLM decides.
        let new = small(json!({ "architectures": ["XForCausalLM"] }));
        assert!(!read(new).unwrap().needs_its_code);
    }

    #[test]
    fn a_file_that_cannot_be_used_says_what_is_wrong() {
        for (config, why) in [
            (
                json!([]),
                "it is not a JSON object, as a model's configuration is",
            ),
            (
                json!({ "model_type": "llama" }),
                "it does not name the model's architecture",
            ),
            (
                small(json!({ "num_hidden_layers": null })),
                "it does not say how many layers the model has",
            ),
            (
                small(json!({ "num_attention_heads": 0 })),
                "it does not say how many attention heads the model has",
            ),
            (
                small(json!({ "num_key_value_heads": [2, 4] })),
                "its `num_key_value_heads` is not a number Tenir can use",
            ),
            (
                small(json!({ "max_position_embeddings": -1 })),
                "its `max_position_embeddings` is not a number Tenir can use",
            ),
            (
                small(json!({ "layer_types": ["full_attention"] })),
                "it says that the model has 4 layers, and describes 1 of them",
            ),
            (
                small(
                    json!({ "num_key_value_heads": u32::MAX, "head_dim": u32::MAX, "num_hidden_layers": u32::MAX }),
                ),
                "its numbers are too large for any model",
            ),
        ] {
            assert_eq!(read(config).unwrap_err(), why);
        }
    }
}
