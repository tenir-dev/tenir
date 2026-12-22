// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! How large a checkpoint's weights are, from its files.
//!
//! Each file is read as it comes, and only the numbers that Tenir needs are
//! kept: a file made to grow in memory does not.

use std::collections::BTreeSet;
use std::fmt;

use serde::Deserialize;
use serde::de::{self, Deserializer, IgnoredAny, MapAccess, Visitor};

/// The most of a safetensors header that Tenir reads. The longest of 240
/// repositories was 1.2 MB.
pub(super) const HEADER_BYTES_MAX: u64 = 4 << 20;

/// The most files that an index may name. The most of 240 repositories was
/// 413.
const FILES_MAX: usize = 2_000;

/// The bytes before a safetensors header, which hold its length.
pub(super) const LENGTH_BYTES: u64 = 8;

/// What `model.safetensors.index.json` says.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Index {
    /// The size of every tensor together, when the index says it.
    pub total: Option<u64>,
    /// The files that hold them.
    pub files: BTreeSet<String>,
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
struct Files(BTreeSet<String>);

impl<'de> Deserialize<'de> for Files {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        struct Each;
        impl<'de> Visitor<'de> for Each {
            type Value = Files;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("the file of each tensor")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Files, A::Error> {
                let mut files = BTreeSet::new();
                while let Some((_, file)) = map.next_entry::<IgnoredAny, String>()? {
                    // One more than may be there, so that it is refused.
                    if files.len() <= FILES_MAX {
                        files.insert(file);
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
    if files.len() > FILES_MAX {
        return Err("it names more files than any real model has".into());
    }
    if files.iter().any(|f| f.contains('/')) {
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
    if len > HEADER_BYTES_MAX {
        return Err("its header is longer than any Tenir reads".into());
    }
    if len > size.saturating_sub(LENGTH_BYTES) {
        return Err("its header is longer than the file itself".into());
    }
    Ok(len)
}

/// The size of the tensors of one safetensors file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Tensors {
    pub stored: u64,
    /// What they take on a GPU: a server loads numbers of 32 and 64 bits at
    /// 16.
    pub loaded: u64,
}

impl<'de> Deserialize<'de> for Tensors {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(field_identifier)]
        enum Name {
            #[serde(rename = "__metadata__")]
            Metadata,
            #[serde(other)]
            Tensor,
        }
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
        struct Each;
        impl<'de> Visitor<'de> for Each {
            type Value = Tensors;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("the tensors of a file")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Tensors, A::Error> {
                let (mut stored, mut saved) = (0u64, 0u64);
                while let Some(name) = map.next_key()? {
                    if let Name::Metadata = name {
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
                    stored = stored.max(end);
                    saved = saved.saturating_add(match dtype {
                        Type::F64 => size - size / 4,
                        Type::F32 => size / 2,
                        Type::Other => 0,
                    });
                }
                Ok(Tensors {
                    stored,
                    loaded: stored.saturating_sub(saved),
                })
            }
        }
        from.deserialize_map(Each)
    }
}

/// The size of the tensors in a safetensors file of `size` bytes, from its
/// whole header. The header has to account for the rest of the file, neither
/// more nor less.
pub(super) fn tensors(header: &[u8], size: u64) -> Result<Tensors, String> {
    let read: Tensors = serde_json::from_slice(header)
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
        assert_eq!(read.files, BTreeSet::from(["1.safetensors".to_owned()]));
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
        assert_eq!(named(FILES_MAX).unwrap().files.len(), FILES_MAX);
        for files in [FILES_MAX + 1, FILES_MAX + 9] {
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

    #[test]
    fn a_header_has_to_match_its_file() {
        let header = br#"{"__metadata__":{"format":"pt"},"w":{"dtype":"F16","shape":[2],"data_offsets":[0,4]}}"#;
        let size = LENGTH_BYTES + header.len() as u64 + 4;
        let four = Tensors {
            stored: 4,
            loaded: 4,
        };
        assert_eq!(tensors(header, size), Ok(four));
        for wrong in [size - 1, size + 1, 0] {
            assert!(
                tensors(header, wrong)
                    .unwrap_err()
                    .contains("does not match")
            );
        }
        // Cut short, as a length that is too small would leave it.
        assert_eq!(
            tensors(&header[..20], size).unwrap_err(),
            "its header is not one of a safetensors file"
        );
        assert!(tensors(br#"{"w":{"dtype":"F16","data_offsets":[4,0]}}"#, size).is_err());
        assert_eq!(tensors(b"{}", 10).unwrap_err(), "it holds no weights");
    }

    #[test]
    fn wide_numbers_are_loaded_at_16_bits() {
        let header = br#"{"a":{"dtype":"F32","data_offsets":[0,8]},"b":{"dtype":"F64","data_offsets":[8,16]},"c":{"dtype":"I32","data_offsets":[16,20]}}"#;
        let read = tensors(header, LENGTH_BYTES + header.len() as u64 + 20).unwrap();
        assert_eq!((read.stored, read.loaded), (20, 4 + 2 + 4));
    }
}
