// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! AX, as Tenir uses it: gateways, workspaces and tasks, over the gRPC API of
//! the AX pack's pin. AX checks no credential; the network policy that
//! admits only Tenir's labelled clients is its only guard.

pub mod api;
pub mod client;

pub use api::{
    AxApi, Credential, Error, Gateway, Injection, Repository, Task, TaskRef, TaskState, TaskStatus,
    Workspace,
};
pub use client::{Ax, CALL_LIMIT, CONNECT_LIMIT};

/// The client generated from the protos. Its modules follow the proto
/// packages, because the generated code reaches across them by path.
#[allow(clippy::all, clippy::pedantic, missing_docs, rustdoc::all)]
pub mod pb {
    pub mod ax {
        pub mod v1alpha1 {
            tonic::include_proto!("ax.v1alpha1");
        }
    }
    pub mod substrate {
        pub mod ateapi {
            pub mod v1 {
                tonic::include_proto!("substrate.ateapi.v1");
            }
        }
    }
    pub mod google {
        pub mod rpc {
            tonic::include_proto!("google.rpc");
        }
    }
}
