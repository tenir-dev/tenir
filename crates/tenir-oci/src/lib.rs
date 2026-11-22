// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Registries and images: the registry probe for preflight, image
//! inspection, and the wrap that appends the runner layer to an image.

pub mod check;
pub mod inspect;
pub mod registry;
pub mod releases;
pub mod wrap;

pub use check::{Check, CheckReport, check};
pub use inspect::{InspectError, Inspection, inspect};
pub use registry::{Access, CredentialSource, Probe, ProbeReport, probe};
pub use wrap::{Endpoint, Wrap, WrapError, Wrapped, wrap};
