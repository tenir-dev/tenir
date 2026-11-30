// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir onboard guide`: what a coding agent follows to onboard the person
//! whose computer it runs on. The text is compiled in, so the guide always
//! matches the release that prints it.

/// The guide, as `crates/tenir/assets/onboard/guide.md` holds it.
pub const GUIDE: &str = include_str!("../../../assets/onboard/guide.md");

/// Prints the guide on the standard output.
pub fn print() {
    print!("{GUIDE}");
}
