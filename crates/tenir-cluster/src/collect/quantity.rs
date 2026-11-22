// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! CPU and memory amounts from Kubernetes quantities.

use std::collections::BTreeMap;

use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use tenir_record::values;

/// Millicores of CPU, or 0 when the quantity is missing or unreadable.
pub fn cpu_millis(quantities: &BTreeMap<String, Quantity>) -> u64 {
    saturate(amount(quantities, "cpu"))
}

/// Bytes of memory, or 0 when the quantity is missing or unreadable.
pub fn memory_bytes(quantities: &BTreeMap<String, Quantity>) -> u64 {
    saturate(amount(quantities, "memory") / 1000)
}

fn amount(quantities: &BTreeMap<String, Quantity>, key: &str) -> u128 {
    quantities
        .get(key)
        .and_then(|q| values::Quantity::parse(&q.0).ok())
        .map_or(0, |q| q.millis())
}

fn saturate(amount: u128) -> u64 {
    u64::try_from(amount).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quantities(pairs: &[(&str, &str)]) -> BTreeMap<String, Quantity> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), Quantity((*v).to_owned())))
            .collect()
    }

    #[test]
    fn reads_cpu_and_memory() {
        let q = quantities(&[("cpu", "12"), ("memory", "8131264Ki")]);
        assert_eq!(cpu_millis(&q), 12_000);
        assert_eq!(memory_bytes(&q), 8_131_264 * 1024);
        assert_eq!(cpu_millis(&quantities(&[("cpu", "250m")])), 250);
        assert_eq!(memory_bytes(&quantities(&[])), 0);
    }
}
