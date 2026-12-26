// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The pages' templates, compiled into the binary. Every value a template
//! shows is escaped for HTML, and no template marks one as safe: text from
//! the cluster, the record or a model reaches a page as text.

use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use minijinja::value::Serde;
use minijinja::{AutoEscape, Environment, UndefinedBehavior, Value};
use serde::Serialize;

use crate::server::{Console, Reader};

/// The templates, by name.
const TEMPLATES: &[(&str, &str)] = &[
    ("base.html", include_str!("../templates/base.html")),
    ("sign-in.html", include_str!("../templates/sign-in.html")),
    ("refused.html", include_str!("../templates/refused.html")),
    ("continue.html", include_str!("../templates/continue.html")),
    ("macros.html", include_str!("../templates/macros.html")),
    ("home.html", include_str!("../templates/home.html")),
    ("workload.html", include_str!("../templates/workload.html")),
    ("model.html", include_str!("../templates/model.html")),
    (
        "accept-part.html",
        include_str!("../templates/accept-part.html"),
    ),
    ("log.html", include_str!("../templates/log.html")),
    ("platform.html", include_str!("../templates/platform.html")),
    (
        "decisions.html",
        include_str!("../templates/decisions.html"),
    ),
    ("decision.html", include_str!("../templates/decision.html")),
    (
        "changelog.html",
        include_str!("../templates/changelog.html"),
    ),
    ("entry.html", include_str!("../templates/entry.html")),
    ("search.html", include_str!("../templates/search.html")),
    ("ask.html", include_str!("../templates/ask.html")),
    ("ask-form.html", include_str!("../templates/ask-form.html")),
    (
        "ask-panel.html",
        include_str!("../templates/ask-panel.html"),
    ),
    ("answer.html", include_str!("../templates/answer.html")),
    ("acted.html", include_str!("../templates/acted.html")),
    ("confirm.html", include_str!("../templates/confirm.html")),
    (
        "not-found.html",
        include_str!("../templates/not-found.html"),
    ),
];

/// The pages' templates.
pub struct Views {
    env: Environment<'static>,
}

impl Default for Views {
    fn default() -> Self {
        Self::new()
    }
}

impl Views {
    pub fn new() -> Self {
        let mut env = Environment::new();
        env.set_undefined_behavior(UndefinedBehavior::Strict);
        env.set_auto_escape_callback(|_| AutoEscape::Html);
        // A fresh value for each action's form, so that a second click
        // sends nothing again.
        env.add_function("nonce", crate::sessions::random);
        // A text of Tenir's in pieces, for the macro `words`.
        env.add_filter("marked", |text: String| {
            Value::from(Serde(crate::pages::said::pieces(&text, &[])))
        });
        for (name, source) in TEMPLATES {
            env.add_template(name, source)
                .unwrap_or_else(|e| unreachable!("the template {name} is not valid: {e}"));
        }
        Self { env }
    }

    /// A page, with `status`.
    pub fn page<T: Serialize>(&self, status: StatusCode, name: &str, context: &T) -> Response {
        let rendered = self
            .env
            .get_template(name)
            .and_then(|t| t.render(Value::from(Serde(context))));
        match rendered {
            Ok(html) => (
                status,
                [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                html,
            )
                .into_response(),
            Err(e) => {
                eprintln!("tenir console: the page {name} could not be drawn: {e:#}");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                    "This page could not be drawn. The console's log says why.\n",
                )
                    .into_response()
            }
        }
    }

    /// A page with status 200.
    pub fn ok<T: Serialize>(&self, name: &str, context: &T) -> Response {
        self.page(StatusCode::OK, name, context)
    }

    /// A page that goes on to `to`, one of the console's own paths, as a
    /// request of the console's own: the session's cookie comes with it.
    pub fn onward(&self, title: &str, said: &str, to: &str) -> Response {
        #[derive(Serialize)]
        struct Onward<'a> {
            title: &'a str,
            said: &'a str,
            to: &'a str,
        }
        self.ok(
            "continue.html",
            &Onward {
                title,
                said,
                to: crate::signin::local(to).as_deref().unwrap_or("/"),
            },
        )
    }

    /// The same page asked for again from here, so that the session's
    /// cookie, which comes only with the console's own requests, comes.
    pub fn again(&self, path: &str) -> Response {
        self.onward("Opening", "Opening the page.", path)
    }

    /// A page that is not there.
    pub async fn not_found(&self, console: &Console, reader: &Reader) -> Response {
        let looked = crate::pages::Looked::read(console).await;
        #[derive(Serialize)]
        struct NotFound {
            title: &'static str,
            shell: crate::pages::Shell,
            said: &'static str,
        }
        self.page(
            StatusCode::NOT_FOUND,
            "not-found.html",
            &NotFound {
                title: "Nothing here",
                shell: crate::pages::Shell::new(console, reader, "", &looked),
                said: "The console has no page at this address.",
            },
        )
    }
}
