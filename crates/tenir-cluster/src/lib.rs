// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Tenir's access to the cluster. Outside Tenir's own namespaces it only
//! reads, except for the one write a pack's Job makes with an account of its
//! own: a missing Secret with a random value.

pub mod client;
pub mod collect;
pub mod config_map;
pub mod events;
pub mod for_models;
pub mod gitops;
pub mod issuer;
pub mod jobs;
pub mod lease;
pub mod restart;
pub mod secret;
pub mod writer;

pub use client::{ActAs, Error, Reader};
pub use collect::{Ask, Collection, Collector, Fact};
pub use writer::{Scope, Writer};

/// Names ring as the process's TLS crypto provider, unless one is named
/// already. adk-rust's HTTP client brings a second provider, and rustls then
/// picks neither on its own; every client the cluster's crates make calls
/// this first.
pub fn tls() {
    // rustls 0.23.48 deprecates ring for its lack of post-quantum key exchange; Tenir keeps ring.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
}
