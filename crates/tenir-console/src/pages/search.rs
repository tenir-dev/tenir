// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The search: workloads, decisions and the changelog, by the words the
//! reader types, read from the keeper for each query and kept nowhere.
//! What matched is listed by kind, workloads first, each row as its own
//! page words it. The console marks the matching words around the text:
//! the marking is never read from the text, which stays text.

use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::Response;
use serde::{Deserialize, Serialize};

use super::changelog::outcome;
use super::facts::{day, record_facts};
use super::{Looked, Shell};
use crate::keeper::KeeperError;
use crate::server::{Console, no_session};

/// The most words a query is read for, and the longest word.
const WORDS: usize = 8;
const LONGEST: usize = 64;

/// A piece of a result's text, marked when it matches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Piece {
    pub text: String,
    pub marked: bool,
}

/// The words of a query, in lower case, each once.
pub fn words(query: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    for word in query.split_whitespace().take(WORDS) {
        let word: String = word
            .chars()
            .take(LONGEST)
            .flat_map(char::to_lowercase)
            .collect();
        if !word.is_empty() && !words.contains(&word) {
            words.push(word);
        }
    }
    words
}

fn lowered(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

/// Whether every word is in the text, whatever its case.
pub fn matches(text: &str, words: &[String]) -> bool {
    let text: String = text.chars().map(lowered).collect();
    words.iter().all(|w| {
        let w: String = w.chars().map(lowered).collect();
        text.contains(&w)
    })
}

/// The text in pieces, each occurrence of a word marked.
pub fn marked(text: &str, words: &[String]) -> Vec<Piece> {
    let chars: Vec<char> = text.chars().collect();
    let low: Vec<char> = chars.iter().copied().map(lowered).collect();
    let mut mark = vec![false; chars.len()];
    for word in words {
        let w: Vec<char> = word.chars().map(lowered).collect();
        if w.is_empty() || w.len() > low.len() {
            continue;
        }
        for start in 0..=low.len() - w.len() {
            if low[start..start + w.len()] == w[..] {
                for m in &mut mark[start..start + w.len()] {
                    *m = true;
                }
            }
        }
    }
    let mut pieces: Vec<Piece> = Vec::new();
    for (c, m) in chars.into_iter().zip(mark) {
        match pieces.last_mut() {
            Some(last) if last.marked == m => last.text.push(c),
            _ => pieces.push(Piece {
                text: c.to_string(),
                marked: m,
            }),
        }
    }
    pieces
}

#[derive(Debug, Clone, Serialize)]
pub struct Found {
    pub href: String,
    pub name: Vec<Piece>,
    pub state: Vec<Piece>,
    pub words: Vec<Piece>,
    /// A workload that is kept, whose state the brand's green marks.
    pub kept: bool,
}

#[derive(Debug, Default, Deserialize)]
pub struct Asked {
    #[serde(default)]
    q: String,
}

#[derive(Serialize)]
struct Page {
    title: String,
    shell: Shell,
    query: String,
    asked: bool,
    read: bool,
    said: Option<String>,
    workloads: Vec<Found>,
    decisions: Vec<Found>,
    changelog: Vec<Found>,
    count: usize,
}

/// `GET /search?q=<words>`.
pub async fn page(
    State(console): State<Arc<Console>>,
    Query(asked): Query<Asked>,
    method: Method,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let Some(reader) = console.reader(&headers) else {
        return no_session(&console, &method, &headers, &uri);
    };
    let query: String = asked.q.chars().take(WORDS * (LONGEST + 1)).collect();
    let words = words(&query);
    let looked = Looked::read(&console).await;
    let mut shell = Shell::new(&console, &reader, "search", &looked);
    shell.query = query.clone();
    let mut page = Page {
        title: if query.trim().is_empty() {
            "Search".to_owned()
        } else {
            format!("Search · \u{201c}{}\u{201d}", query.trim())
        },
        shell,
        query: query.trim().to_owned(),
        asked: !words.is_empty(),
        read: false,
        said: None,
        workloads: Vec::new(),
        decisions: Vec::new(),
        changelog: Vec::new(),
        count: 0,
    };
    if words.is_empty() {
        return console.views.ok("search.html", &page);
    }
    let (status, record) = match (&looked.status, &looked.record) {
        (Ok(status), Ok(record)) => (status, record),
        (Err(e), _) | (_, Err(e)) => {
            page.said = Some(match e {
                KeeperError::Silent { since: Some(at), .. } => format!(
                    "The search reads Tenir's keeper, which has not answered since {}. Try again when it does.",
                    super::clock(*at, jiff::Timestamp::now())
                ),
                KeeperError::Silent { since: None, .. } => {
                    "The search reads Tenir's keeper, which has not answered since the console started. Try again when it does.".to_owned()
                }
                KeeperError::Refused { why, .. } => format!("The search reads Tenir's keeper, which refused: {why}."),
            });
            return console.views.ok("search.html", &page);
        }
    };
    page.read = true;
    for w in &status.workloads {
        let text = format!("{} {} {}", w.workload, w.state, w.because);
        if matches(&text, &words) {
            page.workloads.push(Found {
                href: format!("/workloads/{}", w.workload),
                name: marked(&w.workload, &words),
                state: marked(&w.state, &words),
                words: marked(&w.because, &words),
                kept: w.state == "kept",
            });
        }
    }
    let cluster = console.config.cluster.as_str();
    let mut decisions: Vec<(String, Found)> = record
        .decisions
        .iter()
        .filter(|(_, d)| d.cluster.as_str() == cluster)
        .filter(|(id, d)| {
            matches(
                &format!(
                    "{} {} {} {id}",
                    d.question,
                    d.owner,
                    d.about
                        .as_ref()
                        .map(ToString::to_string)
                        .unwrap_or_default()
                ),
                &words,
            )
        })
        .map(|(id, d)| {
            let state = if d.withdrawn.is_some() {
                "withdrawn"
            } else if d.answer.is_some() {
                "answered"
            } else {
                "open"
            };
            (
                d.opened_at.to_string(),
                Found {
                    href: format!("/decisions/{id}"),
                    name: marked(&d.question, &words),
                    state: marked(&format!("{state} · {}", d.owner), &words),
                    words: Vec::new(),
                    kept: false,
                },
            )
        })
        .collect();
    decisions.sort_by(|a, b| b.0.cmp(&a.0));
    page.decisions = decisions.into_iter().map(|(_, f)| f).collect();
    for (id, entry) in record_facts(record, cluster).entries() {
        if matches(&entry.summary, &words) {
            page.changelog.push(Found {
                href: format!("/changelog/{id}"),
                name: marked(&entry.summary, &words),
                state: marked(
                    &format!("{} {}", outcome(entry), day(entry.opened_at.as_jiff())),
                    &words,
                ),
                words: Vec::new(),
                kept: false,
            });
        }
    }
    page.count = page.workloads.len() + page.decisions.len() + page.changelog.len();
    if page.count == 0 {
        page.said = Some(format!(
            "Nothing on this cluster matches \u{201c}{}\u{201d}. The search looks at workloads, decisions and the changelog.",
            page.query
        ));
    }
    console.views.ok("search.html", &page)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_query_is_its_words_in_lower_case_each_once() {
        assert_eq!(words("  Memory  memory RAISE "), ["memory", "raise"]);
        assert!(words("   ").is_empty());
        assert_eq!(words(&"a ".repeat(20)).len(), 1);
    }

    #[test]
    fn every_word_must_match_whatever_its_case() {
        let w = words("memory intake");
        assert!(matches(
            "claims/intake unmet its last run ended out of Memory",
            &w
        ));
        assert!(!matches("claims/intake kept", &w));
    }

    #[test]
    fn the_marking_is_added_around_the_text_and_never_read_from_it() {
        let pieces = marked("out of <b>memory</b>", &words("memory"));
        assert_eq!(
            pieces,
            [
                Piece {
                    text: "out of <b>".into(),
                    marked: false
                },
                Piece {
                    text: "memory".into(),
                    marked: true
                },
                Piece {
                    text: "</b>".into(),
                    marked: false
                },
            ]
        );
        let accented = marked("Énorme mémoire", &words("MÉMOIRE"));
        assert_eq!(
            accented[1],
            Piece {
                text: "mémoire".into(),
                marked: true
            }
        );
    }
}
