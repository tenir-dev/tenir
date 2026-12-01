// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Registries and images: the registry probe for preflight, image
//! inspection, the wrap that appends the runner layer to an image, and the
//! copy of an image into another registry under its digest, from a registry
//! or from an OCI image layout on disk.

pub mod auth;
pub mod check;
pub mod copy;
pub mod inspect;
pub mod layout;
pub mod registry;
pub mod releases;
pub mod wrap;

pub use check::{Check, CheckReport, check};
pub use copy::{Copied, CopyError, ImageCopy, copy};
pub use inspect::{InspectError, Inspection, inspect};
pub use layout::{LayoutError, Layouts};
pub use registry::{Access, CredentialSource, Probe, ProbeReport, probe};
pub use wrap::{Endpoint, Wrap, WrapError, Wrapped, wrap};
