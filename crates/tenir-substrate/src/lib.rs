// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Agent Substrate, as Tenir sees it: the installer's settings document,
//! worker pools, an actor's lines and exit record in its worker's log, and
//! its usage records.

pub mod guest;
pub mod logs;
pub mod pools;
pub mod settings;
pub mod usage;

pub use logs::{
    ActorRef, Exit, ExitLines, ExitSpec, LogLine, actor_lines, exit_lines, exit_record, output,
};
pub use pools::{Pool, pools, worker_logs};
pub use settings::{Difference, Settings};
pub use usage::{Usage, usage};

/// The guest services' generated client.
#[allow(clippy::all, clippy::pedantic)]
pub mod pb {
    pub mod ateenv {
        pub mod v1alpha {
            tonic::include_proto!("ateenv.v1alpha");
        }
    }
}
