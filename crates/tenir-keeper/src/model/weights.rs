// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! How large a checkpoint's weights are, from its files.
//!
//! Only the numbers and names that Tenir needs are taken from a file as it is
//! parsed: one made to grow in memory does not.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;

use serde::Deserialize;
use serde::de::{self, Deserializer, IgnoredAny, MapAccess, Visitor};

/// The most of a safetensors header that Tenir reads. The longest of 240
/// repositories was 1.2 MB.
pub(super) const HEADER_BYTES_MAX: u64 = 4 << 20;

/// The most files that an index may name. The most of 240 repositories was
/// 413.
const WEIGHT_FILES_MAX: usize = 2_000;

/// The bytes before a safetensors header, which hold its length.
pub(super) const LENGTH_BYTES: u64 = 8;

/// What the names of tensors say of the layers they are in.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Named {
    /// One is for multi-token prediction.
    mtp: bool,
    /// The highest number of a layer.
    layer: u32,
}

impl Named {
    fn add(&mut self, tensor: &str) {
        let parts = || tensor.split('.');
        self.mtp |= parts().any(|part| part.starts_with("mtp"));
        for (part, next) in parts().zip(parts().skip(1)) {
            if let ("layers", Ok(n)) = (part, next.parse()) {
                self.layer = self.layer.max(n);
            }
        }
    }

    /// Whether a server may leave one of them out. It does so with the layers
    /// for multi-token prediction, which some models number after their
    /// `layers`: a model without such layers has `None` there.
    pub fn spare(self, layers: Option<u32>) -> bool {
        self.mtp || layers.is_some_and(|n| self.layer >= n)
    }
}

/// What `model.safetensors.index.json` says.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Index {
    /// The size of every tensor together, when the index says it.
    pub total: Option<u64>,
    /// The files that hold them, and what is in each.
    pub files: BTreeMap<String, Named>,
}

/// A size, or nothing when it is not written as a number.
#[derive(Default)]
struct Size(Option<u64>);

impl<'de> Deserialize<'de> for Size {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        struct Any;
        impl Visitor<'_> for Any {
            type Value = Size;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a size")
            }
            fn visit_u64<E>(self, n: u64) -> Result<Size, E> {
                Ok(Size(Some(n)))
            }
            fn visit_i64<E>(self, _: i64) -> Result<Size, E> {
                Ok(Size(None))
            }
            /// Some tools write the size as a decimal.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            fn visit_f64<E>(self, n: f64) -> Result<Size, E> {
                Ok(Size((n >= 0.0).then_some(n as u64)))
            }
            fn visit_str<E>(self, _: &str) -> Result<Size, E> {
                Ok(Size(None))
            }
            fn visit_unit<E>(self) -> Result<Size, E> {
                Ok(Size(None))
            }
        }
        from.deserialize_any(Any)
    }
}

/// The files that a `weight_map` names, each once.
struct Files(BTreeMap<String, Named>);

impl<'de> Deserialize<'de> for Files {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        struct Each;
        impl<'de> Visitor<'de> for Each {
            type Value = Files;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("the file of each tensor")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Files, A::Error> {
                let mut files = BTreeMap::<String, Named>::new();
                while let Some((tensor, file)) = map.next_entry::<Cow<'_, str>, String>()? {
                    // One more than may be there, so that it is refused.
                    if files.len() <= WEIGHT_FILES_MAX || files.contains_key(&file) {
                        files.entry(file).or_default().add(&tensor);
                    }
                }
                Ok(Files(files))
            }
        }
        from.deserialize_map(Each)
    }
}

pub(super) fn index(json: &[u8]) -> Result<Index, String> {
    #[derive(Default, Deserialize)]
    struct Metadata {
        #[serde(default)]
        total_size: Size,
    }
    #[derive(Deserialize)]
    struct Raw {
        metadata: Option<Metadata>,
        weight_map: Files,
    }
    let raw: Raw = serde_json::from_slice(json)
        .map_err(|_| "it does not say which file holds each part of the weights".to_owned())?;
    let files = raw.weight_map.0;
    if files.is_empty() {
        return Err("it names no weights".into());
    }
    if files.len() > WEIGHT_FILES_MAX {
        return Err("it names more files than any real model has".into());
    }
    if files.keys().any(|f| f.contains('/')) {
        return Err(
            "it names weights in a folder, and a model server looks for them only beside it".into(),
        );
    }
    Ok(Index {
        total: raw.metadata.unwrap_or_default().total_size.0,
        files,
    })
}

/// The length of the header that a safetensors file of `size` bytes starts
/// with, from the file's first bytes.
pub(super) fn header_len(first: &[u8], size: u64) -> Result<u64, String> {
    let len = first
        .first_chunk()
        .map(|bytes| u64::from_le_bytes(*bytes))
        .ok_or_else(|| "it is too short for a safetensors file".to_owned())?;
    if len == 0 {
        return Err("its header is empty".into());
    }
    if len > HEADER_BYTES_MAX {
        return Err("its header is longer than any Tenir reads".into());
    }
    if len > size.saturating_sub(LENGTH_BYTES) {
        return Err("its header is longer than the file itself".into());
    }
    Ok(len)
}

/// The size of the tensors of one safetensors file.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Tensors {
    pub stored: u64,
    /// What they take on a GPU: a server loads numbers of 32 and 64 bits at
    /// 16, unless the weights are quantized.
    pub loaded: u64,
    /// How much of that a server may leave out.
    pub spare: u64,
}

/// What the reading of a header depends on.
#[derive(Debug, Clone, Copy)]
pub(super) struct Reading {
    pub quantized: bool,
    /// See [`Named::spare`].
    pub layers: Option<u32>,
}

impl<'de> Visitor<'de> for Reading {
    type Value = Tensors;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the tensors of a file")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Tensors, A::Error> {
        #[derive(Deserialize)]
        #[serde(field_identifier)]
        enum Type {
            F64,
            F32,
            #[serde(other)]
            Other,
        }
        #[derive(Deserialize)]
        struct Tensor {
            dtype: Type,
            data_offsets: (u64, u64),
        }
        let mut read = Tensors::default();
        let mut last = 0;
        while let Some(name) = map.next_key::<Cow<'_, str>>()? {
            if name == "__metadata__" {
                map.next_value::<IgnoredAny>()?;
                continue;
            }
            let Tensor {
                dtype,
                data_offsets: (start, end),
            } = map.next_value()?;
            let size = end
                .checked_sub(start)
                .ok_or_else(|| de::Error::custom("a tensor ends before it starts"))?;
            let loaded = match dtype {
                Type::F64 if !self.quantized => size / 4,
                Type::F32 if !self.quantized => size / 2,
                _ => size,
            };
            last = last.max(end);
            read.stored = read.stored.saturating_add(size);
            read.loaded = read.loaded.saturating_add(loaded);
            let mut named = Named::default();
            named.add(&name);
            if named.spare(self.layers) {
                read.spare = read.spare.saturating_add(loaded);
            }
        }
        // They lie one after another, with nothing between them.
        if read.stored == last {
            Ok(read)
        } else {
            Err(de::Error::custom("the tensors leave a gap, or overlap"))
        }
    }
}

/// The size of the tensors in a safetensors file of `size` bytes, from its
/// whole header. The header has to account for the rest of the file, neither
/// more nor less.
pub(super) fn tensors(header: &[u8], size: u64, reading: Reading) -> Result<Tensors, String> {
    let mut json = serde_json::Deserializer::from_slice(header);
    let read = json
        .deserialize_map(reading)
        .and_then(|read| json.end().map(|()| read))
        .map_err(|_| "its header is not one of a safetensors file".to_owned())?;
    let rest = size
        .saturating_sub(LENGTH_BYTES)
        .saturating_sub(header.len() as u64);
    if read.stored == 0 {
        Err("it holds no weights".into())
    } else if read.stored == rest {
        Ok(read)
    } else {
        Err("its header does not match the size of the file, so the file may be incomplete".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_index_names_its_files_and_perhaps_their_size() {
        let read = index(
            br#"{"metadata":{"total_size":7,"by":{"x":[1]}},"weight_map":{"a":"1.safetensors","b":"1.safetensors"}}"#,
        )
        .unwrap();
        assert_eq!(read.total, Some(7));
        assert_eq!(
            read.files,
            BTreeMap::from([("1.safetensors".to_owned(), Named::default())])
        );
        for (metadata, total) in [
            ("null", None),
            ("{}", None),
            (r#"{"total_size":null}"#, None),
            (r#"{"total_size":"7"}"#, None),
            (r#"{"total_size":-7}"#, None),
            (r#"{"total_size":7.0}"#, Some(7)),
        ] {
            let json = format!(r#"{{"metadata":{metadata},"weight_map":{{"a":"1.safetensors"}}}}"#);
            assert_eq!(index(json.as_bytes()).unwrap().total, total, "{metadata}");
        }
        assert_eq!(index(br#"{"weight_map":{"a":"1"}}"#).unwrap().total, None);
        assert_eq!(
            index(br#"{"weight_map":{}}"#).unwrap_err(),
            "it names no weights"
        );
        assert!(index(b"[]").is_err());
    }

    #[test]
    fn an_index_of_too_many_files_or_of_a_folder_is_refused() {
        let named = |files: usize| {
            let map: Vec<_> = (0..files).map(|n| format!(r#""{n}":"{n}""#)).collect();
            index(format!(r#"{{"weight_map":{{{}}}}}"#, map.join(",")).as_bytes())
        };
        let most = WEIGHT_FILES_MAX;
        assert_eq!(named(most).unwrap().files.len(), most);
        for files in [most + 1, most + 9] {
            assert_eq!(
                named(files).unwrap_err(),
                "it names more files than any real model has"
            );
        }
        let folder = index(br#"{"weight_map":{"a":"model/1.safetensors"}}"#);
        assert!(folder.unwrap_err().contains("in a folder"));
    }

    #[test]
    fn a_header_that_lies_about_its_length_is_refused() {
        let first = |len: u64| len.to_le_bytes().to_vec();
        assert_eq!(header_len(&first(92), 100), Ok(92));
        assert_eq!(
            header_len(&first(93), 100).unwrap_err(),
            "its header is longer than the file itself"
        );
        for len in [HEADER_BYTES_MAX + 1, u64::MAX] {
            assert_eq!(
                header_len(&first(len), u64::MAX).unwrap_err(),
                "its header is longer than any Tenir reads"
            );
        }
        assert!(header_len(b"short", 100).is_err());
    }

    const PLAIN: Reading = Reading {
        quantized: false,
        layers: None,
    };

    /// Reads a header whose file holds `bytes` after it.
    fn of(header: &str, bytes: u64, reading: Reading) -> Result<Tensors, String> {
        let size = LENGTH_BYTES + header.len() as u64 + bytes;
        tensors(header.as_bytes(), size, reading)
    }

    #[test]
    fn a_header_has_to_match_its_file() {
        let header = r#"{"__metadata__":{"format":"pt"},"w":{"dtype":"F16","shape":[2],"data_offsets":[0,4]}}"#;
        let four = Tensors {
            stored: 4,
            loaded: 4,
            spare: 0,
        };
        assert_eq!(of(header, 4, PLAIN), Ok(four));
        for wrong in [0, 3, 5] {
            let e = of(header, wrong, PLAIN).unwrap_err();
            assert!(e.contains("does not match"), "{e}");
        }
        for broken in [
            // Cut short, as a length that is too small would leave it.
            &header[..20],
            r#"{"w":{"dtype":"F16","data_offsets":[4,0]}}"#,
            // A gap, and two tensors in one place.
            r#"{"w":{"dtype":"F16","data_offsets":[2,4]}}"#,
            r#"{"v":{"dtype":"F16","data_offsets":[0,4]},"w":{"dtype":"F16","data_offsets":[0,4]}}"#,
        ] {
            assert_eq!(
                of(broken, 4, PLAIN).unwrap_err(),
                "its header is not one of a safetensors file"
            );
        }
        assert_eq!(of("{}", 0, PLAIN).unwrap_err(), "it holds no weights");
    }

    /// The layers for multi-token prediction have a name of their own, or
    /// come after the model's layers.
    #[test]
    fn what_a_server_may_leave_out_is_told_by_its_name() {
        let spare = |tensor: &str, layers| {
            let mut named = Named::default();
            named.add(tensor);
            named.spare(layers)
        };
        assert!(spare("mtp.fc.weight", None));
        assert!(spare("model.mtp_layers.0.w", None));
        assert!(spare("model.layers.61.mlp.w", Some(61)));
        assert!(!spare("model.layers.61.mlp.w", None));
        assert!(!spare("model.layers.60.mlp.w", Some(61)));
        assert!(!spare("lm_head.weight", Some(61)));

        let header = r#"{"model.layers.0.w":{"dtype":"F32","data_offsets":[0,8]},"mtp.w":{"dtype":"F32","data_offsets":[8,12]}}"#;
        let read = |quantized| {
            let reading = Reading { quantized, ..PLAIN };
            let read = of(header, 12, reading).unwrap();
            (read.stored, read.loaded, read.spare)
        };
        assert_eq!(read(false), (12, 6, 2));
        // Quantized weights are loaded as they are.
        assert_eq!(read(true), (12, 12, 4));
    }

    #[test]
    fn wide_numbers_are_loaded_at_16_bits() {
        let header = r#"{"a":{"dtype":"F32","data_offsets":[0,8]},"b":{"dtype":"F64","data_offsets":[8,16]},"c":{"dtype":"I32","data_offsets":[16,20]}}"#;
        let read = of(header, 20, PLAIN).unwrap();
        assert_eq!((read.stored, read.loaded), (20, 4 + 2 + 4));
    }
}
