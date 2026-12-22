// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Packs: what Tenir knows about each component it installs, shipped inside
//! the release. This crate is also the only place that produces the
//! generated tree.

pub mod gate;
pub mod index;
pub mod mirror;
pub mod model;
pub mod needs;
pub mod render;
pub mod requirements;
pub mod sizing;

pub use index::{Index, IndexError};
pub use model::{Check, LargestPod, Pack, Requirement};
pub use needs::Needs;
pub use render::{Generated, RenderError, render};
pub use requirements::{Finding, Observations, Status, evaluate, planned_room, platform_room};
