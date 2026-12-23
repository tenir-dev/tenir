// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a checkpoint's `config.json` says of the model.

use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use super::cache::{CacheType, Kept, KvCache};
use super::known;
use super::refusal::Missing;
use crate::draft::shown;

/// The most layers that Tenir takes a model to have. The most seen in a real
/// one is 137.
const LAYERS_MAX: u32 = 1_000;

/// The unknown layer types that a sentence names.
const NAMED_MAX: usize = 3;

/// What Tenir reads of a `config.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Config {
    /// The type of each layer, when the file lists them.
    pub layer_types: Vec<String>,
    pub heads: u32,
    pub kv_heads: u32,
    pub head_dim: u32,
    pub longest_context: u64,
    pub mtp_layers: u32,
    pub quantization: Option<String>,
    pub kv: KvCache,
}

/// Why Tenir cannot go on with a `config.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Unusable {
    /// What is wrong with the file, as the end of a sentence that names it.
    Broken(String),
    /// Nothing is wrong with it: it does not say this, or not in a way that
    /// Tenir reads.
    Unclear(Missing),
}

/// What a layer keeps of a request in the KV cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Keeps {
    EveryToken,
    LastTokens,
    /// A state of one size, whatever the request's length.
    State,
    EveryTokenAndState,
    Nothing,
}

/// The layer types that Transformers defines, as far as their names say
/// what they keep.
fn keeps(layer_type: &str) -> Option<Keeps> {
    match layer_type {
        "full_attention" | "attention" => Some(Keeps::EveryToken),
        "sliding_attention" => Some(Keeps::LastTokens),
        "linear_attention" | "mamba" | "conv" => Some(Keeps::State),
        "hybrid" => Some(Keeps::EveryTokenAndState),
        "moe" => Some(Keeps::Nothing),
        _ => None,
    }
}

/// Settings that only a model has whose layers are not all alike. Seen
/// without a list of the layers' types, they say that some layers keep less
/// than the whole request, and not which.
const MIXED: &[&str] = &[
    "attn_layer",
    "attn_type_list",
    "block_configs",
    "compress_ratios",
    "conv_",
    "full_att",
    "hybrid",
    "layers_block_type",
    "linear_",
    "mamba",
    "ssm_",
];

/// The model types whose cache vLLM compresses when the configuration has a
/// `kv_lora_rank`.
const COMPRESSED: &[&str] = &[
    "axk1",
    "bailing_hybrid",
    "deepseek_v2",
    "deepseek_v3",
    "deepseek_v32",
    "deepseek_v4",
    "glm4_moe_lite",
    "glm_moe_dsa",
    "kimi_k2",
    "kimi_linear",
    "longcat_flash",
    "longcat_flash_ngram",
    "pangu_ultra_moe",
];

/// The names under which vLLM looks for the longest length. It takes the
/// least of them.
const LENGTHS: &[&str] = &[
    "max_position_embeddings",
    "n_positions",
    "max_seq_len",
    "seq_length",
    "max_sequence_length",
    "max_seq_length",
    "seq_len",
];

/// The names under which a multimodal model keeps its text part.
const TEXT_PARTS: &[&str] = &["text_config", "llm_config", "language_config"];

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
    fn number(&self, names: &[&str]) -> Result<Option<u32>, Unusable> {
        let Some((name, value)) = names.iter().find_map(|n| Some((*n, self.get(n)?))) else {
            return Ok(None);
        };
        if value.is_array() || value.is_object() {
            // One number for each layer, as some models have.
            return Err(Unusable::Unclear(Missing::Memory));
        }
        value
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| Unusable::Broken(format!("its `{name}` is not a number Tenir can use")))
    }

    /// [`Self::number`], when it has to be there and above zero.
    fn needed(&self, names: &[&str]) -> Result<u32, Unusable> {
        self.number(names)?
            .filter(|n| *n > 0)
            .ok_or(Unusable::Unclear(Missing::Memory))
    }

    fn is(&self, name: &str) -> bool {
        self.get(name) == Some(&Value::Bool(true))
    }

    fn model_type(&self) -> &'a str {
        self.get("model_type")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    fn text_part(&self) -> &'a Map<String, Value> {
        self.text.unwrap_or(self.all)
    }
}

/// A checkpoint's file, also when it has a number that JSON does not have.
pub(super) fn parse<T: DeserializeOwned>(json: &[u8]) -> Option<T> {
    serde_json::from_slice(json)
        .or_else(|_| serde_json::from_slice(&without_infinity(json)))
        .ok()
}

/// The file without the numbers that JSON does not have. Python writes them
/// all the same, and some real files have one.
fn without_infinity(json: &[u8]) -> Vec<u8> {
    let mut plain = Vec::with_capacity(json.len());
    let (mut rest, mut in_text) = (json, false);
    while let Some((&byte, after)) = rest.split_first() {
        let number = [b"-Infinity".as_slice(), b"Infinity", b"NaN"]
            .into_iter()
            .find_map(|n| rest.strip_prefix(n))
            .filter(|_| !in_text);
        if let Some(after) = number {
            plain.extend_from_slice(b"null");
            rest = after;
            continue;
        }
        plain.push(byte);
        rest = after;
        if byte == b'"' {
            in_text = !in_text;
        } else if let (true, b'\\', Some((&escaped, after))) = (in_text, byte, rest.split_first()) {
            plain.push(escaped);
            rest = after;
        }
    }
    plain
}

/// How a checkpoint says that it is quantized.
#[derive(Clone, Copy)]
struct Quantization<'a> {
    /// A part of its own in the files that ModelOpt writes.
    part: &'a Map<String, Value>,
    all: &'a Map<String, Value>,
}

impl<'a> Quantization<'a> {
    fn get(self, name: &str) -> Option<&'a Value> {
        let says = |v: &&Value| match v {
            Value::Null => false,
            Value::String(s) => !s.is_empty(),
            Value::Object(o) => !o.is_empty(),
            _ => true,
        };
        let get = |of: &'a Map<String, Value>| of.get(name).filter(says);
        get(self.part).or_else(|| get(self.all))
    }

    fn method(self) -> Option<&'a str> {
        self.get("quant_method")
            .or_else(|| self.get("quant_algo"))
            .and_then(Value::as_str)
    }

    fn is_modelopt(self) -> bool {
        let producer = self.get("producer").and_then(|p| p.get("name"));
        let older = producer.is_some_and(|name| name == "modelopt")
            || self.part.contains_key("modelopt_quant_config");
        let method = self.method().unwrap_or_default().to_lowercase();
        // It says nothing of the cache alone.
        method.starts_with("modelopt") || (older && self.get("quant_algo").is_some())
    }

    /// The type that the checkpoint declares for the numbers of its cache,
    /// where vLLM reads it, or nothing when Tenir does not know that type.
    fn cache_type(self) -> Option<CacheType> {
        let scheme = self.get("kv_cache_scheme");
        let bits = |of: &Value| {
            let float = of.get("type").is_some_and(|t| t == "float");
            of.get("num_bits").and_then(Value::as_u64).filter(|_| float)
        };
        if self.is_modelopt() {
            return match scheme.or_else(|| self.get("kv_cache_quant_algo")) {
                None => Some(CacheType::Bits16),
                Some(Value::String(name)) if name.eq_ignore_ascii_case("fp8") => {
                    Some(CacheType::Fp8)
                }
                Some(Value::String(name)) if name.eq_ignore_ascii_case("nvfp4") => {
                    Some(CacheType::Nvfp4)
                }
                Some(of) => match bits(of) {
                    Some(8) if of.get("dynamic") == Some(&Value::Bool(false)) => {
                        Some(CacheType::Fp8)
                    }
                    Some(4) => Some(CacheType::Nvfp4),
                    _ => None,
                },
            };
        }
        // vLLM reads it in one other kind of checkpoint.
        match (self.method(), scheme) {
            (Some("compressed-tensors" | "compressed_tensors"), Some(of)) => {
                (bits(of) == Some(8)).then_some(CacheType::Fp8)
            }
            _ => Some(CacheType::Bits16),
        }
    }
}

/// A `config.json`, read as far as every model's is alike.
pub(super) struct ConfigFile {
    all: Map<String, Value>,
    /// The first is the one a server looks for first.
    architectures: Vec<String>,
}

impl ConfigFile {
    /// The error says what is wrong with the file, as the end of a sentence
    /// that names it.
    pub fn parse(json: &[u8]) -> Result<Self, String> {
        let all: Map<String, Value> = parse(json)
            .ok_or_else(|| "it is not a JSON object, as a model's configuration is".to_owned())?;
        let architectures: Vec<String> = all
            .get("architectures")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        if architectures.is_empty() {
            return Err("it does not name the model's architecture".into());
        }
        Ok(Self { all, architectures })
    }

    pub fn architecture(&self) -> &str {
        self.architectures.first().map_or("", String::as_str)
    }

    /// The model's type at the top of the file, which is the one that picks
    /// the code that reads it.
    pub fn model_type(&self) -> Option<&str> {
        self.all.get("model_type").and_then(Value::as_str)
    }

    /// Whether the repository brings code of this kind: `AutoConfig` for the
    /// configuration, `AutoModel…` for the model. Only the map at the top of
    /// the file is ever used, whatever its text part says.
    fn brings(&self, kind: &str) -> bool {
        self.all
            .get("auto_map")
            .and_then(Value::as_object)
            .is_some_and(|map| {
                map.iter()
                    .any(|(name, code)| name.starts_with(kind) && !code.is_null())
            })
    }

    /// Reading the configuration runs the repository's code.
    pub fn needs_code(&self) -> bool {
        self.brings("AutoConfig") && !self.model_type().is_some_and(known::model_type)
    }

    /// Building the model runs the repository's code.
    pub fn needs_model_code(&self) -> bool {
        self.brings("AutoModel") && !self.architectures.iter().any(|a| known::architecture(a))
    }

    /// Whether the file leaves out how the weights are quantized. An older
    /// checkpoint can say it in a file of its own.
    pub fn lacks_quantization(&self) -> bool {
        self.all
            .get("quantization_config")
            .is_none_or(Value::is_null)
    }

    /// Takes in that other file, as vLLM does.
    pub fn add_quantization(&mut self, json: &[u8]) -> Result<(), String> {
        let read: Map<String, Value> =
            parse(json).ok_or_else(|| "it is not a JSON object".to_owned())?;
        self.all.insert("quantization_config".into(), read.into());
        Ok(())
    }

    /// The first that vLLM finds.
    fn quantization(&self) -> Option<Quantization<'_>> {
        let text = self.all.get("text_config");
        let all = [
            self.all.get("quantization_config"),
            text.and_then(|t| t.get("quantization_config")),
            self.all.get("compression_config"),
        ]
        .into_iter()
        .find_map(|found| found?.as_object())?;
        let part = all.get("quantization").and_then(Value::as_object);
        Some(Quantization {
            part: part.unwrap_or(all),
            all,
        })
    }

    fn settings(&self) -> Settings<'_> {
        Settings {
            text: TEXT_PARTS
                .iter()
                .find_map(|part| self.all.get(*part).and_then(Value::as_object)),
            all: &self.all,
        }
    }

    pub fn read(&self) -> Result<Config, Unusable> {
        let settings = self.settings();
        if settings.is("is_encoder_decoder") {
            // Its decoder keeps a second cache, of what the encoder read.
            return Err(Unusable::Unclear(Missing::Memory));
        }
        let layers =
            settings.needed(&["num_hidden_layers", "n_layer", "n_layers", "num_layers"])?;
        if layers > LAYERS_MAX {
            return Err(Unusable::Broken(format!(
                "it says that the model has {layers} layers, and no real model has so many"
            )));
        }
        let heads = settings.needed(&["num_attention_heads", "n_head", "n_heads"])?;
        let kv_heads = kv_heads(&settings, heads)?;
        let head_dim = match settings
            .number(&["head_dim", "hidden_size_per_head"])?
            .filter(|n| *n > 0)
        {
            Some(n) => n,
            None => settings.needed(&["hidden_size", "n_embd", "d_model", "n_embed"])? / heads,
        };
        if head_dim == 0 {
            return Err(Unusable::Unclear(Missing::Memory));
        }
        let longest_context = longest_context(&settings)?;
        let mtp_layers = settings
            .number(&["mtp_num_hidden_layers", "num_nextn_predict_layers"])?
            .unwrap_or(0);
        let layer_types = layer_types(&settings, layers).map_err(Unusable::Broken)?;
        let quantization = self.quantization();
        let kv = kv_cache(
            &settings,
            &layer_types,
            layers,
            longest_context,
            (kv_heads, head_dim),
            quantization.map_or(Some(CacheType::Bits16), Quantization::cache_type),
        )?;

        Ok(Config {
            layer_types,
            heads,
            kv_heads,
            head_dim,
            longest_context,
            mtp_layers,
            quantization: quantization
                .and_then(Quantization::method)
                .map(str::to_owned),
            kv,
        })
    }
}

/// The most tokens that the model reads.
fn longest_context(settings: &Settings<'_>) -> Result<u64, Unusable> {
    // Cohere's models have this one beside a smaller one, and it goes first.
    // vLLM reads it only where the text part's settings are.
    let text = Settings {
        text: None,
        all: settings.text_part(),
    };
    // Some files have a number there that no model reaches, and it says
    // nothing.
    let first = text
        .get("model_max_length")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| *n > 0);
    let mut lengths = Vec::from_iter(first);
    if first.is_none() {
        for name in LENGTHS {
            lengths.extend(settings.number(&[name])?);
        }
    }
    let length = lengths
        .into_iter()
        .min()
        .filter(|n| *n > 0)
        .ok_or(Unusable::Unclear(Missing::Length))?;
    let stretched = stretched(settings, length)?;
    Ok(first.map_or(stretched, |first| stretched.max(first.into())))
}

/// The length with the positions stretched, as the configuration can ask.
/// Most models that do it give the length they have before it.
fn stretched(settings: &Settings<'_>, length: u32) -> Result<u64, Unusable> {
    // These say the length that they have after it.
    if settings.model_type().contains("gemma3") {
        return Ok(length.into());
    }
    let Some(all) = settings
        .get("rope_scaling")
        .or_else(|| settings.get("rope_parameters"))
        .and_then(Value::as_object)
    else {
        return Ok(length.into());
    };
    // Some have one for each type of layer. They stretch by the same.
    let each: Vec<_> = if !all.is_empty() && all.values().all(Value::is_object) {
        all.values().filter_map(Value::as_object).collect()
    } else {
        vec![all]
    };
    let (mut before, mut factor) = (f64::from(length), 1.0);
    for rope in each {
        let kind = rope
            .get("rope_type")
            .or_else(|| rope.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("default");
        if matches!(kind, "su" | "longrope" | "llama3") {
            continue;
        }
        let number = |name: &str| rope.get(name).and_then(Value::as_f64);
        factor = number("factor").unwrap_or(factor);
        if kind == "yarn" {
            before = number("original_max_position_embeddings").unwrap_or(before);
        }
    }
    let after = before * factor;
    if !(1.0..=f64::from(u32::MAX)).contains(&after) {
        return Err(Unusable::Unclear(Missing::Length));
    }
    // It is in the range of the type, and a part of a token is none.
    Ok(after as u64)
}

/// The number of KV heads, under each name that vLLM reads it from, in its
/// order. A model that names none has one for each head.
fn kv_heads(settings: &Settings<'_>, heads: u32) -> Result<u32, Unusable> {
    let falcon = matches!(
        settings.model_type(),
        "falcon" | "RefinedWeb" | "RefinedWebModel"
    );
    if falcon && settings.is("multi_query") && !settings.is("new_decoder_architecture") {
        return Ok(1);
    }
    let apart = Settings {
        text: settings.get("attn_config").and_then(Value::as_object),
        all: settings.text_part(),
    };
    let found = match apart.number(&["kv_n_heads"])? {
        None => settings.number(&[
            "n_head_kv",
            "num_kv_heads",
            "num_key_value_heads",
            "multi_query_group_num",
            "num_attention_groups",
        ])?,
        found => found,
    };
    match found {
        None => Ok(heads),
        Some(0) => Err(Unusable::Unclear(Missing::Memory)),
        Some(n) => Ok(n),
    }
}

/// The type of each of the model's `layers`, or nothing when the file does
/// not list them. Some files list the MTP layers too, at the end.
fn layer_types(settings: &Settings<'_>, layers: u32) -> Result<Vec<String>, String> {
    let Some(listed) = settings.get("layer_types") else {
        return Ok(Vec::new());
    };
    let not_names = || "its `layer_types` is not a list of names".to_owned();
    let listed = listed.as_array().ok_or_else(not_names)?;
    if listed.len() < layers as usize {
        return Err(format!(
            "it says that the model has {layers} layers, and describes {} of them",
            listed.len()
        ));
    }
    listed
        .iter()
        .take(layers as usize)
        .map(|t| t.as_str().map(str::to_owned))
        .collect::<Option<_>>()
        .ok_or_else(not_names)
}

/// How many layers keep what.
#[derive(Debug, Default)]
struct Layers {
    /// They keep every token.
    every: u32,
    /// They keep the last tokens.
    last: u32,
    /// They keep every token, or none: the files do not say.
    perhaps: u32,
    /// They keep every token, or the last ones: the files do not say.
    either: u32,
    /// Some keep a state, or may keep one.
    state: bool,
}

const STATE: &str =
    "some of its layers keep a state for each request, and only the running server says how large";

/// Counts the layers by what they keep. The second value says why it is not
/// sure, when it is not.
fn count(
    settings: &Settings<'_>,
    layer_types: &[String],
    layers: u32,
    window: Option<u32>,
    longest_context: u64,
) -> Result<(Layers, Option<String>), Unusable> {
    // The last layers of some models use the cache of earlier ones.
    let own = layers.saturating_sub(settings.number(&["num_kv_shared_layers"])?.unwrap_or(0));
    // A window as long as the longest request keeps all of it.
    let short = window.is_some_and(|w| u64::from(w) < longest_context);
    let mut of = Layers::default();

    if !layer_types.is_empty() {
        let mut unknown: Vec<&str> = Vec::new();
        for name in layer_types.iter().take(own as usize) {
            match keeps(name) {
                Some(Keeps::Nothing) => {}
                Some(Keeps::State) => of.state = true,
                Some(Keeps::EveryToken) => of.every += 1,
                Some(Keeps::EveryTokenAndState) => {
                    of.every += 1;
                    of.state = true;
                }
                Some(Keeps::LastTokens) if short => of.last += 1,
                Some(Keeps::LastTokens) if window.is_some() => of.every += 1,
                _ => {
                    of.perhaps += 1;
                    of.state = true;
                    if unknown.len() < NAMED_MAX && !unknown.contains(&name.as_str()) {
                        unknown.push(name);
                    }
                }
            }
        }
        let unsure = if unknown.is_empty() {
            of.state.then(|| STATE.to_owned())
        } else {
            let names: Vec<_> = unknown.iter().map(|n| shown(n)).collect();
            Some(format!(
                "Tenir does not know how much its layers of type {} keep",
                names.join(", ")
            ))
        };
        return Ok((of, unsure));
    }

    // One layer in so many keeps every token, and the others a state.
    if let Some(interval) = settings
        .number(&["full_attention_interval"])?
        .filter(|n| *n > 0)
    {
        of.every = own / interval;
        of.state = interval > 1;
        let unsure = of.state.then(|| STATE.to_owned());
        return Ok((of, unsure));
    }
    // One layer in so many keeps every token, and the others the last ones.
    let pattern = settings
        .get("sliding_window_pattern")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .or(match settings.model_type() {
            "gemma2" => Some(2),
            "gemma3" | "gemma3_text" => Some(6),
            _ => None,
        })
        .filter(|n| *n > 0);
    if let (true, Some(pattern)) = (short, pattern) {
        of.every = own / pattern;
        of.last = own - of.every;
        return Ok((of, None));
    }
    // A list that says 1, for full attention, of every layer.
    let alike = |value: &Value| {
        let each = value.as_array().filter(|of| of.len() >= layers as usize);
        each.is_some_and(|of| of.iter().all(|kind| kind == 1))
    };
    let mixed = settings.text_part().iter().any(|(name, value)| {
        // One layer in every one has full attention: all of them.
        let each = name == "full_attn_mod" && value == 1;
        !value.is_null() && !each && !alike(value) && MIXED.iter().any(|m| name.starts_with(m))
    });
    if mixed {
        of.perhaps = own;
        of.state = true;
    } else if short {
        of.either = own;
    } else {
        of.every = own;
        return Ok((of, None));
    }
    let why = "its configuration does not say which layers keep the whole request";
    Ok((of, Some(why.into())))
}

/// What one layer keeps of one token: so many heads, each of so many bytes.
#[derive(Debug, Clone, Copy)]
struct Unit {
    heads: u32,
    head_bytes: u64,
}

impl Unit {
    /// A key and a value for each head.
    fn plain(heads: u32, head_dim: u32, of_type: CacheType) -> Self {
        Self {
            heads,
            head_bytes: 2 * of_type.bytes(head_dim.into()),
        }
    }
}

/// `declared` is the type that the checkpoint declares for the cache's
/// numbers, or nothing when Tenir does not know it.
fn kv_cache(
    settings: &Settings<'_>,
    layer_types: &[String],
    layers: u32,
    longest_context: u64,
    (kv_heads, head_dim): (u32, u32),
    declared: Option<CacheType>,
) -> Result<KvCache, Unusable> {
    let window = match settings.get("use_sliding_window") {
        Some(Value::Bool(false)) => None,
        _ => settings.number(&["sliding_window"])?.filter(|n| *n > 0),
    };
    let (of, mut unsure) = count(settings, layer_types, layers, window, longest_context)?;

    let rank = settings.number(&["kv_lora_rank"])?.filter(|n| *n > 0);
    // vLLM keeps the compressed cache of a sparse model at 8 or 16 bits, by
    // the GPU. What it does with another type for one is not known here.
    let sparse = rank.is_some() && settings.get("index_topk").is_some();
    let of_type = declared.filter(|t| rank.is_none() || (*t == CacheType::Bits16 && !sparse));
    let (large, small) = match (of_type, rank) {
        (Some(of_type), _) => (of_type, of_type),
        (None, None) => (CacheType::Bits16, CacheType::Nvfp4),
        (None, Some(_)) => (CacheType::Bits16, CacheType::Fp8),
    };
    if of_type.is_none() {
        let why = if sparse {
            "how it keeps its cache depends on the GPU"
        } else if rank.is_some() {
            "it compresses its cache and declares a type for it, and Tenir does not count both"
        } else {
            "it declares a type for its cache that Tenir does not know"
        };
        unsure = Some(why.into());
    }

    // The layers that keep every token have heads of their own in Gemma 4.
    let full_heads = match settings.number(&["num_global_key_value_heads"])? {
        Some(n) if n > 0 && settings.is("attention_k_eq_v") => n,
        _ => kv_heads,
    };
    let full_dim = settings
        .number(&["global_head_dim"])?
        .filter(|n| *n > 0)
        .unwrap_or(head_dim);
    let last = |of_type| Unit::plain(kv_heads, head_dim, of_type);
    let mut full_most = Unit::plain(full_heads, full_dim, large);
    let mut full_least = Unit::plain(full_heads, full_dim, small);
    if let Some(rank) = rank {
        // One value, which every GPU keeps whole.
        let rope = settings.number(&["qk_rope_head_dim"])?.unwrap_or(0);
        let values = u64::from(rank) + u64::from(rope);
        let one = |head_bytes| Unit {
            heads: 1,
            head_bytes,
        };
        full_least = one(small.bytes(values));
        if !COMPRESSED.contains(&settings.model_type()) {
            unsure = Some("it may compress its cache, in a way Tenir does not count".into());
        } else {
            // A sparse model has an index beside it, at 8 bits, with 4 bytes
            // for each 128.
            let index = match settings.number(&["index_head_dim"])? {
                Some(n) if sparse => u64::from(n),
                _ => 0,
            };
            full_most = one(large.bytes(values) + index + index / 32);
        }
    }

    let kept = |layers: u32, unit: Unit, last: Option<u32>| Kept {
        layers,
        heads: unit.heads,
        head_bytes: unit.head_bytes,
        last: last.map(u64::from),
    };
    let there = |all: [Kept; 2]| all.into_iter().filter(|k| k.layers > 0).collect();
    Ok(KvCache {
        of_layers: layers,
        of_type,
        most: there([
            kept(of.every + of.perhaps + of.either, full_most, None),
            kept(of.last, last(large), window),
        ]),
        least: there([
            kept(of.every, full_least, None),
            kept(of.last + of.either, last(small), window),
        ]),
        state: of.state,
        unsure,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn file(config: &Value) -> ConfigFile {
        ConfigFile::parse(config.to_string().as_bytes()).unwrap()
    }

    fn read(config: Value) -> Result<Config, Unusable> {
        file(&config).read()
    }

    /// A small model of 4 layers, with `more` set over it.
    fn small(more: Value) -> Value {
        let mut config = json!({
            "architectures": ["LlamaForCausalLM"],
            "model_type": "llama",
            "num_hidden_layers": 4,
            "num_attention_heads": 8,
            "num_key_value_heads": 2,
            "hidden_size": 512,
            "max_position_embeddings": 65536,
        });
        let more = more.as_object().unwrap().clone();
        config.as_object_mut().unwrap().extend(more);
        config
    }

    /// The bytes of one token in one head of one layer of the small model.
    const HEAD: u64 = 2 * 2 * 64;

    fn all(layers: u32) -> Kept {
        Kept {
            layers,
            heads: 2,
            head_bytes: HEAD,
            last: None,
        }
    }

    fn last(layers: u32, tokens: u64) -> Kept {
        Kept {
            last: Some(tokens),
            ..all(layers)
        }
    }

    /// The same model with layers that keep a state: only its other layers
    /// are counted.
    fn with_state(more: Value) -> Vec<Kept> {
        let kv = read(small(more.clone())).unwrap().kv;
        assert_eq!((&kv.most, kv.state), (&kv.least, true), "{more}");
        assert_eq!(kv.unsure.unwrap(), STATE, "{more}");
        kv.most
    }

    /// The layers that keep tokens, for a model that says all of it.
    fn sure(more: Value) -> Vec<Kept> {
        let kv = read(small(more.clone())).unwrap().kv;
        assert_eq!((&kv.most, &kv.unsure), (&kv.least, &None), "{more}");
        assert!(!kv.state && kv.of_type.is_some(), "{more}");
        kv.most
    }

    #[test]
    fn a_plain_model_keeps_a_cache_in_every_layer() {
        assert_eq!(sure(json!({})), [all(4)]);
        assert_eq!(all(4).bytes_per_token(1), 4 * 2 * HEAD);
    }

    #[test]
    fn a_state_is_not_counted_and_said_so() {
        for (kind, layers) in [
            ("linear_attention", 1),
            ("mamba", 1),
            ("conv", 1),
            ("hybrid", 4),
        ] {
            let types = [kind, kind, kind, "full_attention"];
            assert_eq!(with_state(json!({ "layer_types": types })), [all(layers)]);
        }
        assert_eq!(
            with_state(json!({ "full_attention_interval": 4 })),
            [all(1)]
        );
        // A layer of experts alone keeps nothing at all.
        let types = ["moe", "full_attention", "moe", "full_attention"];
        assert_eq!(sure(json!({ "layer_types": types })), [all(2)]);
    }

    #[test]
    fn a_layer_type_tenir_does_not_know_may_keep_all_or_nothing() {
        let types = [
            "full_attention",
            "linear_attention",
            "wave`mixing",
            "wave`mixing",
        ];
        let kv = read(small(json!({ "layer_types": types }))).unwrap().kv;
        assert_eq!((kv.most, kv.least), (vec![all(3)], vec![all(1)]));
        assert!(kv.state);
        assert_eq!(
            kv.unsure.unwrap(),
            "Tenir does not know how much its layers of type `wave'mixing` keep"
        );
        // Its sentence stops at three names.
        let types = ["a", "b", "c", "d"];
        let kv = read(small(json!({ "layer_types": types }))).unwrap().kv;
        assert!(kv.unsure.unwrap().contains(" `a`, `b`, `c` keep"));
        assert!(kv.least.is_empty());
    }

    #[test]
    fn layers_that_keep_the_last_tokens_are_apart() {
        let types = json!([
            "sliding_attention",
            "sliding_attention",
            "sliding_attention",
            "full_attention"
        ]);
        let with = |window| json!({ "layer_types": types, "sliding_window": window });
        assert_eq!(sure(with(128)), [all(1), last(3, 128)]);
        // A window as long as the longest request keeps all of it.
        assert_eq!(sure(with(65536)), [all(4)]);
        // Without the number of tokens they keep, they may keep all.
        let kv = read(small(json!({ "layer_types": types }))).unwrap().kv;
        assert_eq!((kv.most, kv.least), (vec![all(4)], vec![all(1)]));
        assert!(kv.unsure.is_some());
    }

    #[test]
    fn a_pattern_stands_for_a_list_of_layers() {
        assert_eq!(sure(json!({ "full_attention_interval": 1 })), [all(4)]);
        assert_eq!(
            sure(json!({ "sliding_window_pattern": 2, "sliding_window": 128 })),
            [all(2), last(2, 128)]
        );
        // The pattern of Gemma 3 when its file names none: 1 in 6.
        assert_eq!(
            sure(
                json!({ "model_type": "gemma3_text", "num_hidden_layers": 7, "sliding_window": 128 })
            ),
            [all(1), last(6, 128)]
        );
        assert_eq!(
            sure(json!({ "num_kv_shared_layers": 3 })),
            [all(1)],
            "the other layers use its cache"
        );
    }

    #[test]
    fn a_mixed_model_that_does_not_list_its_layers_has_bounds() {
        for more in [
            json!({ "mamba_d_state": 16 }),
            json!({ "full_attn_idxs": [1] }),
            json!({ "hybrid_override_pattern": "M*M*" }),
            json!({ "attn_type_list": [1, 1, 0, 1] }),
        ] {
            let kv = read(small(more.clone())).unwrap().kv;
            assert_eq!((kv.most, kv.least), (vec![all(4)], vec![]), "{more}");
            assert!(kv.unsure.is_some() && kv.state, "{more}");
        }
        assert_eq!(sure(json!({ "attn_type_list": [1, 1, 1, 1] })), [all(4)]);
        // As Phi-4-mini says it.
        assert_eq!(sure(json!({ "full_attn_mod": 1 })), [all(4)]);
        let one_in_two = read(small(json!({ "full_attn_mod": 2 }))).unwrap();
        assert!(one_in_two.kv.unsure.is_some());
        let window = json!({ "sliding_window": 1024 });
        let kv = read(small(window)).unwrap().kv;
        assert_eq!((kv.most, kv.least), (vec![all(4)], vec![last(4, 1024)]));
        assert!(!kv.state);
        let off = json!({ "sliding_window": 1024, "use_sliding_window": false });
        assert_eq!(sure(off), [all(4)]);
    }

    #[test]
    fn a_compressed_cache_is_one_value_on_every_gpu() {
        let one = |head_bytes| Kept {
            heads: 1,
            head_bytes,
            ..all(4)
        };
        let rank = |model_type: &str| json!({ "model_type": model_type, "kv_lora_rank": 512, "qk_rope_head_dim": 64 });
        assert_eq!(sure(rank("deepseek_v3")), [one(1152)]);
        assert_eq!(one(1152).bytes_per_token(8), 4 * 1152);
        // vLLM does not compress the cache of every model with a rank.
        let kv = read(small(rank("minicpm3"))).unwrap().kv;
        assert_eq!((kv.most, kv.least), (vec![all(4)], vec![one(1152)]));
        assert!(kv.unsure.is_some());
        // DeepSeek V3.2 keeps an index beside it.
        let mut sparse = rank("deepseek_v32");
        sparse["index_topk"] = json!(2048);
        sparse["index_head_dim"] = json!(128);
        let kv = read(small(sparse)).unwrap().kv;
        assert_eq!((kv.most, kv.least), (vec![one(1152 + 132)], vec![one(576)]));
        assert_eq!(kv.of_type, None);
        // A type that it declares may not be kept.
        let mut declared = rank("deepseek_v3");
        declared["quantization_config"] =
            json!({ "quant_method": "modelopt", "kv_cache_quant_algo": "FP8" });
        let kv = read(small(declared)).unwrap().kv;
        assert_eq!((kv.most, kv.least), (vec![one(1152)], vec![one(576)]));
        assert_eq!(kv.of_type, None);
    }

    #[test]
    fn the_cache_is_of_the_type_that_the_checkpoint_declares() {
        let float =
            |bits, dynamic| json!({ "type": "float", "num_bits": bits, "dynamic": dynamic });
        let modelopt =
            |name: &str, value: Value| json!({ "quant_method": "modelopt", name: value });
        let older = |algo: &str| {
            json!({ "producer": { "name": "modelopt" },
                "quantization": { "quant_algo": "FP8", "kv_cache_quant_algo": algo } })
        };
        let tensors = |scheme: Value| json!({ "quant_method": "compressed-tensors", "kv_cache_scheme": scheme });
        let (whole, fp8, nvfp4) = (
            Some(CacheType::Bits16),
            Some(CacheType::Fp8),
            Some(CacheType::Nvfp4),
        );
        for (declares, of_type) in [
            (older("FP8"), fp8),
            (older("nvfp4"), nvfp4),
            (older("INT8"), None),
            (older(""), whole),
            (modelopt("kv_cache_scheme", float(8, false)), fp8),
            (modelopt("kv_cache_scheme", float(4, true)), nvfp4),
            (modelopt("kv_cache_scheme", float(8, true)), None),
            (modelopt("kv_cache_scheme", Value::Null), whole),
            (tensors(float(8, false)), fp8),
            (tensors(float(4, false)), None),
            (tensors(Value::Null), whole),
            // vLLM reads it for no other kind.
            (
                json!({ "quant_method": "gptq", "kv_cache_scheme": float(8, false) }),
                whole,
            ),
        ] {
            let kv = read(small(json!({ "quantization_config": declares.clone() })))
                .unwrap()
                .kv;
            assert_eq!(kv.of_type, of_type, "{declares}");
            let bytes = |of: &[Kept]| of[0].head_bytes;
            let (least, most) = match of_type {
                Some(CacheType::Bits16) => (HEAD, HEAD),
                Some(CacheType::Fp8) => (HEAD / 2, HEAD / 2),
                Some(CacheType::Nvfp4) => (72, 72),
                None => (72, HEAD),
            };
            assert_eq!(
                (bytes(&kv.least), bytes(&kv.most)),
                (least, most),
                "{declares}"
            );
            assert_eq!(kv.unsure.is_some(), of_type.is_none(), "{declares}");
        }
    }

    #[test]
    fn the_longest_length_is_the_one_that_vllm_takes() {
        let longest = |more: Value| read(small(more)).unwrap().longest_context;
        // Command R+ has both, and reads the longer one.
        assert_eq!(longest(json!({ "model_max_length": 131_072 })), 131_072);
        assert_eq!(longest(json!({ "model_max_length": 0 })), 65_536);
        // Beside a text part, it says nothing of it.
        let apart = json!({ "model_max_length": 131_072, "text_config": { "hidden_size": 512 } });
        assert_eq!(longest(apart), 65_536);
        assert_eq!(longest(json!({ "seq_length": 2_048 })), 2_048);
        // What Python writes for "no limit".
        let none: Value =
            serde_json::from_str(r#"{"model_max_length":1000000000000000019884624838656}"#)
                .unwrap();
        assert_eq!(longest(none), 65_536);
    }

    #[test]
    fn positions_that_are_stretched_make_a_longer_length() {
        let longest = |more: Value| read(small(more)).map(|c| c.longest_context);
        for (rope, length) in [
            // Vicuna 16K says the length before it.
            (json!({ "type": "linear", "factor": 4.0 }), 262_144),
            (json!({ "rope_type": "dynamic", "factor": 2.5 }), 163_840),
            // DeepSeek V3 says the one after it.
            (
                json!({ "type": "yarn", "factor": 40, "original_max_position_embeddings": 4_096 }),
                163_840,
            ),
            (json!({ "type": "yarn", "factor": 2.0 }), 131_072),
            (json!({ "rope_type": "llama3", "factor": 8.0 }), 65_536),
            (json!({ "type": "su", "factor": 8.0 }), 65_536),
            (json!({ "type": "longrope", "short_factor": [1.0] }), 65_536),
            (
                json!({ "type": "mrope", "mrope_section": [16, 24, 24] }),
                65_536,
            ),
            (json!({ "type": "linear", "factor": null }), 65_536),
            (json!({ "rope_theta": 10_000.0 }), 65_536),
            (json!({}), 65_536),
            (
                json!({ "full_attention": { "rope_type": "linear", "factor": 8.0 },
                    "sliding_attention": { "rope_type": "default" } }),
                524_288,
            ),
        ] {
            for name in ["rope_scaling", "rope_parameters"] {
                let more = json!({ name: rope.clone() });
                assert_eq!(longest(more), Ok(length), "{name}: {rope}");
            }
        }
        let gemma = json!({ "model_type": "gemma3_text",
            "rope_scaling": { "rope_type": "linear", "factor": 8.0 } });
        assert_eq!(longest(gemma), Ok(65_536));
        // The longest that the file says itself stays allowed.
        let both = json!({ "model_max_length": 65_536, "rope_scaling":
            { "type": "yarn", "factor": 2.0, "original_max_position_embeddings": 4_096 } });
        assert_eq!(longest(both), Ok(65_536));
        for factor in [0.0, -1.0, 1e12] {
            let none = json!({ "rope_scaling": { "type": "linear", "factor": factor } });
            assert_eq!(longest(none), Err(Unusable::Unclear(Missing::Length)));
        }
    }

    #[test]
    fn every_name_of_the_kv_heads_is_read() {
        let heads = |more: Value| {
            let mut config = small(more);
            config
                .as_object_mut()
                .unwrap()
                .remove("num_key_value_heads");
            read(config).unwrap().kv_heads
        };
        assert_eq!(heads(json!({})), 8);
        for name in [
            "n_head_kv",
            "num_kv_heads",
            "multi_query_group_num",
            "num_attention_groups",
        ] {
            assert_eq!(heads(json!({ name: 4 })), 4, "{name}");
        }
        assert_eq!(heads(json!({ "attn_config": { "kv_n_heads": 4 } })), 4);
        let falcon = |new: bool| {
            json!({ "model_type": "falcon", "multi_query": true, "num_kv_heads": 4,
                "new_decoder_architecture": new })
        };
        assert_eq!(heads(falcon(false)), 1);
        assert_eq!(heads(falcon(true)), 4);
    }

    #[test]
    fn only_code_that_is_needed_counts() {
        let needs = |more: Value| {
            let file = file(&small(more));
            (file.needs_code(), file.needs_model_code())
        };
        let map =
            json!({ "AutoConfig": "configuration_x.X", "AutoModelForCausalLM": "modeling_x.X" });
        assert_eq!(needs(json!({ "auto_map": map })), (false, false));
        // vLLM has this model's code, and only the repository its
        // configuration's.
        let internlm = json!({ "auto_map": map, "model_type": "internlm2",
            "architectures": ["InternLM2ForCausalLM"] });
        assert_eq!(needs(internlm), (true, false));
        // The text part's own map says nothing, and hides nothing.
        let own = json!({ "auto_map": map, "architectures": ["XForCausalLM"],
            "text_config": { "auto_map": {} } });
        assert_eq!(needs(own), (false, true));
        // An architecture Tenir has not heard of, and no code: vLLM decides.
        let new = json!({ "architectures": ["XForCausalLM"], "model_type": "x" });
        assert_eq!(needs(new), (false, false));
        let ocr = json!({ "auto_map": map, "model_type": "deepseek_vl_v2",
            "architectures": ["DeepseekOCRForCausalLM"] });
        assert_eq!(needs(ocr), (false, false));
    }

    /// Some files list their MTP layers too, at the end.
    #[test]
    fn a_layer_type_past_the_last_layer_is_left_out() {
        let types = ["full_attention"; 5];
        assert_eq!(sure(json!({ "layer_types": types })), [all(4)]);
        let read = read(small(json!({ "layer_types": types }))).unwrap();
        assert_eq!(read.layer_types.len(), 4);
    }

    #[test]
    fn a_file_that_cannot_be_used_says_what_is_wrong() {
        for (json, why) in [
            (
                "[]",
                "it is not a JSON object, as a model's configuration is",
            ),
            (
                r#"{"model_type":"llama"}"#,
                "it does not name the model's architecture",
            ),
        ] {
            assert_eq!(ConfigFile::parse(json.as_bytes()).err().unwrap(), why);
        }
        for (more, why) in [
            (
                json!({ "max_position_embeddings": -1 }),
                "its `max_position_embeddings` is not a number Tenir can use",
            ),
            (
                json!({ "layer_types": ["full_attention"] }),
                "it says that the model has 4 layers, and describes 1 of them",
            ),
            (
                json!({ "num_hidden_layers": u32::MAX }),
                "it says that the model has 4294967295 layers, and no real model has so many",
            ),
        ] {
            assert_eq!(read(small(more)), Err(Unusable::Broken(why.into())));
        }
    }

    #[test]
    fn a_number_that_json_does_not_have_is_no_reason_to_refuse() {
        let json = r#"{"architectures":["a\"NaN"],"x":[0.0,Infinity,-Infinity,NaN]}"#;
        let file = ConfigFile::parse(json.as_bytes()).unwrap();
        assert_eq!(file.architecture(), "a\"NaN");
        assert_eq!(file.all["x"], json!([0.0, null, null, null]));
        assert!(ConfigFile::parse(br#"{"architectures":["x"],"y":Inf}"#).is_err());
    }

    #[test]
    fn a_model_described_in_another_way_is_no_fault_of_the_file() {
        for (more, missing) in [
            (json!({ "num_hidden_layers": null }), Missing::Memory),
            (json!({ "num_attention_heads": 0 }), Missing::Memory),
            (json!({ "num_key_value_heads": [2, 4] }), Missing::Memory),
            (json!({ "is_encoder_decoder": true }), Missing::Memory),
            (json!({ "max_position_embeddings": null }), Missing::Length),
        ] {
            let read = read(small(more.clone()));
            assert_eq!(read, Err(Unusable::Unclear(missing)), "{more}");
        }
    }
}
