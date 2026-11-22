// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Adoption: what Tenir finds on the cluster before it installs a component.
//! Adoption is narrow for now. An Agent Substrate at the pack's pinned
//! release is taken over, through a change that ops approve and that records
//! it with the reason "found at adoption"; the install's converging Job then
//! applies Tenir's settings to it, so it is not installed again. Anything
//! else Tenir finds, such as another Substrate release or an AX it did not
//! build, is reported with the difference, and Tenir stops.

use tenir_record::changelog::CheckRecord;

/// The reason a component taken over is recorded with.
pub const FOUND_AT_ADOPTION: &str = "found at adoption";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    Nothing,
    /// The pack's release runs already. The checks are what Tenir looked at.
    Adoptable {
        evidence: Vec<CheckRecord>,
    },
    /// Something Tenir may not take over.
    Foreign {
        difference: String,
    },
}
