// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a checkpoint's `tokenizer_config.json` says of the code that turns
//! text into tokens.

use std::fmt;

use serde::Deserialize;
use serde::de::{Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

use super::{config, known};

/// Whether the repository brings a tokenizer of its own.
#[derive(Default)]
struct Brings(bool);

impl<'de> Deserialize<'de> for Brings {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(field_identifier)]
        enum Name {
            AutoTokenizer,
            #[serde(other)]
            Other,
        }
        struct Map;
        impl<'de> Visitor<'de> for Map {
            type Value = Brings;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("the code of each part")
            }
            fn visit_unit<E>(self) -> Result<Brings, E> {
                Ok(Brings(false))
            }
            /// An older form, which names the tokenizer's code alone.
            fn visit_seq<A: SeqAccess<'de>>(self, mut list: A) -> Result<Brings, A::Error> {
                while list.next_element::<IgnoredAny>()?.is_some() {}
                Ok(Brings(true))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Brings, A::Error> {
                let mut brings = false;
                while let Some((name, code)) = map.next_entry::<Name, Option<IgnoredAny>>()? {
                    brings |= matches!(name, Name::AutoTokenizer) && code.is_some();
                }
                Ok(Brings(brings))
            }
        }
        from.deserialize_any(Map)
    }
}

/// Whether a server runs the repository's code to read text for a model of
/// this type. The error says what is wrong with the file, as the end of a
/// sentence that names it.
pub(super) fn needs_code(json: &[u8], model_type: Option<&str>) -> Result<bool, String> {
    #[derive(Deserialize)]
    struct Raw {
        #[serde(default)]
        auto_map: Brings,
        tokenizer_class: Option<String>,
    }
    let raw: Raw = config::parse(json).ok_or_else(|| {
        "it does not say how the model reads text, as such a file does".to_owned()
    })?;
    Ok(raw.auto_map.0 && !known::tokenizer(model_type, raw.tokenizer_class.as_deref()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_tokenizer_that_no_library_has_needs_code() {
        let kimi = r#"{"added_tokens_decoder":{"1":{}},"tokenizer_class":"TikTokenTokenizer",
            "auto_map":{"AutoTokenizer":["tokenization_kimi.TikTokenTokenizer",null]}}"#;
        let needs = |json: &str, model_type| needs_code(json.as_bytes(), Some(model_type));
        assert_eq!(needs(kimi, "kimi_k2"), Ok(true));
        assert_eq!(needs_code(kimi.as_bytes(), None), Ok(true));
        // vLLM reads text for this type itself, whatever the file says.
        assert_eq!(needs(kimi, "internlm2"), Ok(false));
        let fast = kimi.replace("\"TikTokenTokenizer\"", "\"Qwen2TokenizerFast\"");
        assert_eq!(needs(&fast, "x"), Ok(false));
        assert_eq!(needs(r#"{"auto_map":["a.B",null]}"#, "x"), Ok(true));
        for none in [
            "{}",
            r#"{"auto_map":null}"#,
            r#"{"model_max_length":Infinity}"#,
            r#"{"auto_map":{"AutoProcessor":"a.B","AutoTokenizer":null}}"#,
        ] {
            assert_eq!(needs(none, "x"), Ok(false), "{none}");
        }
        assert!(needs("[1]", "x").is_err());
    }
}
