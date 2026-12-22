// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Agent Substrate, as Tenir sees it: the installer's settings document,
//! worker pools, an actor's lines and exit record in its worker's log, its
//! usage records, and a client of its control API.

pub mod control;
#[cfg(any(test, feature = "fake"))]
pub mod fake;
pub mod guest;
pub mod logs;
pub mod pools;
pub mod settings;
pub mod usage;

pub use control::{Control, Error as ControlError};
pub use logs::{
    ActorRef, Exit, ExitLines, ExitSpec, LogLine, RUNNER_MESSAGES_AT, actor_lines, exit_lines,
    exit_record, output, output_lines,
};
pub use pools::{Pool, pools, worker_logs};
pub use settings::{Difference, Settings};
pub use usage::{Usage, usage};

/// The generated clients, and the control API's server for the fake. The
/// modules follow the proto packages, because the generated code reaches
/// across them by path.
#[allow(clippy::all, clippy::pedantic, missing_docs, rustdoc::all, dead_code)]
pub mod pb {
    pub mod ateenv {
        pub mod v1alpha {
            tonic::include_proto!("ateenv.v1alpha");
        }
    }
    pub mod substrate {
        pub mod ateapi {
            pub mod v1 {
                tonic::include_proto!("substrate.ateapi.v1");
            }
        }
    }
}
