// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What every page shares, as the keyboard and a narrow screen meet it: the
//! landmarks with their names, the keyboard's way through in reading order
//! with the skip link first, a label on every control, the parts that
//! refresh in place, and the stylesheet's narrow layout. A browser walks
//! the same pages by keyboard at 390 px in the suite.

mod common;

use common::standin::{self, idle, runs, views};
use common::{decoded, get, sign_in, world_at};

const PAGES: &[&str] = &[
    "/",
    "/workloads/growth/release-notes",
    "/workloads/claims/intake/runs/intake-29421000/log",
    "/platform",
    "/decisions",
    "/decisions/20261120t070003-release-notes-memory",
    "/changelog",
    "/changelog/20261120t070003-build",
    "/search?q=memory",
];

/// The opening tags of an element kind, attributes and all.
fn tags<'a>(html: &'a str, name: &str) -> Vec<&'a str> {
    html.split(&format!("<{name}"))
        .skip(1)
        .filter(|rest| rest.starts_with([' ', '>']))
        .map(|rest| &rest[..rest.find('>').unwrap_or(rest.len())])
        .collect()
}

#[tokio::test]
async fn every_page_has_the_shell_s_landmarks_and_a_way_through_by_keyboard() {
    let keeper = standin::serve(runs(), views(), idle()).await;
    let world = world_at(&keeper, false).await;
    let cookie = sign_in(&world, "alice").await;
    for path in PAGES {
        let answer = get(&world.app, path, &[("__Host-tenir", &cookie)]).await;
        assert!(answer.status.is_success(), "{path}: {}", answer.status);
        let html = decoded(&answer.body);
        // Landmarks, each with a name where there are several of a kind.
        assert!(html.contains("<html lang=\"en\">"), "{path}");
        assert!(
            html.contains(
                r#"<meta name="viewport" content="width=device-width, initial-scale=1">"#
            )
        );
        assert_eq!(tags(&html, "header").len(), 1, "{path}: one banner");
        assert!(html.contains(r#"<nav aria-label="Pages">"#), "{path}");
        assert!(
            html.contains(r#"role="search" aria-label="Search""#),
            "{path}"
        );
        assert_eq!(tags(&html, "main").len(), 1, "{path}: one main");
        assert!(html.contains(r#"<main id="main" tabindex="-1">"#));
        assert_eq!(tags(&html, "h1").len(), 1, "{path}: one first heading");
        // The keyboard's way through is the reading order: no stop is
        // moved ahead, and the first is the skip link to the page.
        assert!(
            !html.contains("tabindex=\"1") && !html.contains("tabindex=\"2"),
            "{path}"
        );
        let body = &html[html.find("<body").unwrap()..];
        let first = body.find("<a ").unwrap();
        assert!(
            body[first..].starts_with(r##"<a class="skip" href="#main">"##),
            "{path}"
        );
        // Every control has a label: the search box its label, every button
        // and link its words.
        for input in tags(&html, "input") {
            if input.contains("type=\"hidden\"") {
                continue;
            }
            let id = input
                .split("id=\"")
                .nth(1)
                .and_then(|r| r.split('"').next())
                .unwrap_or_else(|| panic!("{path}: {input}"));
            assert!(
                html.contains(&format!("<label for=\"{id}\"")),
                "{path}: {input}"
            );
        }
        for (open, close) in [("<button", "</button>"), ("<a ", "</a>")] {
            for piece in html.split(open).skip(1) {
                let inside = &piece[piece.find('>').unwrap() + 1..piece.find(close).unwrap()];
                let words = common::text(inside);
                assert!(!words.trim().is_empty(), "{path}: {open}{piece:.80}");
            }
        }
        // Parts that refresh in place, each once.
        let mut names: Vec<&str> = html
            .split("data-part=\"")
            .skip(1)
            .map(|r| r.split('"').next().unwrap())
            .collect();
        let count = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), count, "{path}: {names:?}");
        assert!(
            names.contains(&"looked") && names.contains(&"banner"),
            "{path}"
        );
        // Something announces a change in words, without taking the focus.
        assert!(html.contains(
            r#"<div id="announce" class="visually-hidden" aria-live="polite" aria-atomic="true">"#
        ));
    }
}

#[tokio::test]
async fn a_narrow_screen_reads_tables_as_lists_in_the_same_order() {
    let world = common::world(false).await;
    let css = get(&world.app, "/assets/console.css", &[]).await.body;
    let narrow = &css[css
        .find("@media (max-width: 720px)")
        .expect("a narrow layout")..];
    for rule in [
        "table.listable td::before",
        "content: attr(data-label)",
        "table.listable thead",
        "dl.card",
        // A run in two lines; the page links, Search and Ask in one row,
        // and the search box on the search page.
        "table.runs tr::after",
        ".top .search",
        ".top nav li.nav-search",
        ".search.here",
    ] {
        assert!(narrow.contains(rule), "{rule}");
    }
    assert!(
        css.contains("@media (prefers-color-scheme: dark)"),
        "light and dark"
    );
    assert!(css.contains(":focus-visible"), "the focus shows");
    // Every cell of a table that becomes a list carries its label.
    let keeper = standin::serve(runs(), views(), idle()).await;
    let world = world_at(&keeper, false).await;
    let cookie = sign_in(&world, "alice").await;
    for path in ["/workloads/growth/release-notes", "/platform"] {
        let html = get(&world.app, path, &[("__Host-tenir", &cookie)])
            .await
            .body;
        for cell in tags(&html, "td") {
            assert!(cell.contains("data-label=\""), "{path}: <td{cell}>");
        }
    }
}

#[tokio::test]
async fn the_script_refreshes_parts_and_announces_without_taking_the_focus() {
    let world = common::world(false).await;
    let script = get(&world.app, "/assets/console.js", &[]).await.body;
    for needed in [
        "document.activeElement",
        "aria-disabled",
        "data-stale",
        "announce(",
        "document.hidden",
        "importNode",
    ] {
        assert!(script.contains(needed), "{needed}");
    }
    for never in ["innerHTML = ", "outerHTML", "eval(", "document.write"] {
        assert!(!script.contains(never), "{never}");
    }
    // The focus moves only when the reader opens or closes the ask panel,
    // never when a part refreshes.
    let refresh = &script[script.find("const refresh = async").unwrap()..];
    let refresh = &refresh[..refresh.find("\n  };\n").unwrap()];
    assert!(!refresh.contains("focus("), "{refresh}");
}
