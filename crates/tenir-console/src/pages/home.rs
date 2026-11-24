// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Home: what wants the reader, and whether everything runs as promised.

use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, Method, Uri};
use axum::response::Response;
use serde::Serialize;

use super::{Looked, Shell};
use crate::server::{Console, no_session};

#[derive(Serialize)]
struct Home {
    title: &'static str,
    shell: Shell,
    tenir: Option<String>,
}

/// `GET /`.
pub async fn page(
    State(console): State<Arc<Console>>,
    method: Method,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let Some(reader) = console.reader(&headers) else {
        return no_session(&console, &method, &headers, &uri);
    };
    let looked = Looked::read(&console).await;
    console.views.ok(
        "home.html",
        &Home {
            title: "Home",
            shell: Shell::new(&console, &reader, "home", &looked),
            tenir: None,
        },
    )
}
