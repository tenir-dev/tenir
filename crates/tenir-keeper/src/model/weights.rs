// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! How large a checkpoint's weights are, from its files.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde_json::Value;

/// The most of a safetensors header that Tenir reads. A header names each
/// tensor in about 100 bytes, and a large model has some thousands of them.
pub(super) const HEADER_BYTES_MAX: u64 = 16 << 20;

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

pub(super) fn index(json: &[u8]) -> Result<Index, String> {
    #[derive(Deserialize)]
    struct Raw {
        #[serde(default)]
        metadata: Value,
        weight_map: BTreeMap<String, String>,
    }
    let raw: Raw = serde_json::from_slice(json)
        .map_err(|_| "it does not say which file holds each part of the weights".to_owned())?;
    if raw.weight_map.is_empty() {
        return Err("it names no weights".into());
    }
    Ok(Index {
        // Some tools write the size as a decimal: what Tenir cannot read as
        // a whole number, it takes from the files.
        total: raw.metadata.get("total_size").and_then(Value::as_u64),
        files: raw.weight_map.into_values().collect(),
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

/// The size of the tensors in a safetensors file of `size` bytes, from its
/// whole header. The header has to account for the rest of the file, neither
/// more nor less.
pub(super) fn tensor_bytes(header: &[u8], size: u64) -> Result<u64, String> {
    #[derive(Deserialize)]
    struct Tensor {
        data_offsets: (u64, u64),
    }
    let broken = || "its header is not one of a safetensors file".to_owned();
    let mut tensors: BTreeMap<String, Value> =
        serde_json::from_slice(header).map_err(|_| broken())?;
    tensors.remove("__metadata__");
    let mut end = 0;
    for tensor in tensors.into_values() {
        let tensor: Tensor = serde_json::from_value(tensor).map_err(|_| broken())?;
        end = end.max(tensor.data_offsets.1);
    }
    let rest = size
        .saturating_sub(LENGTH_BYTES)
        .saturating_sub(header.len() as u64);
    if end == 0 {
        Err("it holds no weights".into())
    } else if end == rest {
        Ok(end)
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
            br#"{"metadata":{"total_size":7},"weight_map":{"a":"1.safetensors","b":"1.safetensors"}}"#,
        )
        .unwrap();
        assert_eq!(read.total, Some(7));
        assert_eq!(read.files, BTreeSet::from(["1.safetensors".to_owned()]));
        let read = index(br#"{"weight_map":{"a":"1.safetensors"}}"#).unwrap();
        assert_eq!(read.total, None);
        assert_eq!(
            index(br#"{"weight_map":{}}"#).unwrap_err(),
            "it names no weights"
        );
        assert!(index(b"[]").is_err());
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
        assert_eq!(tensor_bytes(header, size), Ok(4));
        for wrong in [size - 1, size + 1, 0] {
            assert!(
                tensor_bytes(header, wrong)
                    .unwrap_err()
                    .contains("does not match")
            );
        }
        // Cut short, as a length that is too small would leave it.
        assert_eq!(
            tensor_bytes(&header[..20], size).unwrap_err(),
            "its header is not one of a safetensors file"
        );
        assert_eq!(tensor_bytes(b"{}", 10).unwrap_err(), "it holds no weights");
    }
}
