// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What Tenir says, laid out for a page: sentence by sentence, with its marks
//! as code, and with a link where it names a pull request or a decision. No
//! word of it changes.

use serde::Serialize;

/// A piece of what Tenir says: a command or a name in the type of code, or a
/// place in the console where it leads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Piece {
    pub text: String,
    pub code: bool,
    pub href: Option<String>,
}

impl Piece {
    fn plain(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            code: false,
            href: None,
        }
    }
}

/// `#12` leads to where that pull request stands.
fn linked(text: &str, pieces: &mut Vec<Piece>) {
    let mut rest = text;
    while let Some(at) = rest.find('#') {
        let (before, from) = rest.split_at(at);
        let digits = from[1..].bytes().take_while(u8::is_ascii_digit).count();
        let (number, after) = from.split_at(1 + digits);
        if digits == 0 {
            pieces.push(Piece::plain(&rest[..at + 1]));
        } else {
            pieces.push(Piece::plain(before));
            pieces.push(Piece {
                href: Some(format!("/changes/{}", &number[1..])),
                ..Piece::plain(number)
            });
        }
        rest = after;
    }
    pieces.push(Piece::plain(rest));
}

/// What Tenir says, word for word, with its marks as the page shows them. A
/// command that answers one of `decisions` leads to the page that does.
pub fn pieces(said: &str, decisions: &[&str]) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let parts: Vec<&str> = said.split('`').collect();
    // A mark that is never closed is a mark of the text's own.
    let whole = parts.len() % 2 == 1;
    if !whole {
        linked(said, &mut pieces);
    }
    for (n, part) in parts.iter().enumerate().filter(|_| whole) {
        if n % 2 == 0 {
            linked(part, &mut pieces);
            continue;
        }
        let id = part.strip_prefix("tenir decide ");
        let id = id.and_then(|rest| rest.split_whitespace().next());
        pieces.push(Piece {
            text: (*part).to_owned(),
            code: true,
            href: id
                .filter(|id| decisions.contains(id))
                .map(|id| format!("/decisions/{id}")),
        });
    }
    pieces.retain(|piece| !piece.text.is_empty());
    pieces
}

/// The sentences of what Tenir says, each with the mark that ends it. A name or
/// a command in marks stays whole.
pub fn sentences(said: &str) -> Vec<String> {
    let mut all = vec![String::new()];
    let mut marked = false;
    let mut letters = said.trim().chars().peekable();
    while let Some(letter) = letters.next() {
        marked ^= letter == '`';
        if let Some(last) = all.last_mut() {
            last.push(letter);
        }
        if matches!(letter, '.' | '?') && !marked && letters.peek() == Some(&' ') {
            letters.next();
            all.push(String::new());
        }
    }
    all.retain(|said| !said.is_empty());
    // A status ends without one.
    if let Some(last) = all.last_mut()
        && !last.ends_with(['.', '?'])
    {
        last.push('.');
    }
    all
}

/// The first sentence, without its marks: what a list has room for.
pub fn first_sentence(said: &str) -> String {
    let first = sentences(said).into_iter().next();
    first.map_or_else(String::new, |first| {
        first.trim_end_matches('.').replace('`', "")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_status_is_read_sentence_by_sentence_and_no_word_is_lost() {
        let said = "its server is stopped. It said: `no. 7 failed`. support answers with `tenir decide d-1 retry` in #12.";
        assert_eq!(
            sentences(said),
            [
                "its server is stopped.",
                "It said: `no. 7 failed`.",
                "support answers with `tenir decide d-1 retry` in #12."
            ]
        );
        assert_eq!(
            first_sentence("`answers` waits. Then more"),
            "answers waits"
        );
        assert_eq!(sentences(""), Vec::<String>::new());
    }

    #[test]
    fn a_name_is_code_and_what_leads_somewhere_is_a_link() {
        let shown = |said: &str| -> Vec<(String, bool, Option<String>)> {
            let pieces = pieces(said, &["d-1"]).into_iter();
            pieces.map(|p| (p.text, p.code, p.href)).collect()
        };
        assert_eq!(
            shown("after #11, with `tenir decide d-1 retry` or `retry`"),
            [
                ("after ".to_owned(), false, None),
                ("#11".to_owned(), false, Some("/changes/11".to_owned())),
                (", with ".to_owned(), false, None),
                (
                    "tenir decide d-1 retry".to_owned(),
                    true,
                    Some("/decisions/d-1".to_owned())
                ),
                (" or ".to_owned(), false, None),
                ("retry".to_owned(), true, None),
            ]
        );
        // A decision that is no longer open has no page to answer it on, and
        // a mark by itself is no code.
        for said in ["C# and `tenir decide d-2 retry`", "one ` alone, and no #"] {
            let pieces = pieces(said, &["d-1"]);
            assert!(pieces.iter().all(|p| p.href.is_none()), "{pieces:?}");
            let text: String = pieces.iter().map(|p| p.text.as_str()).collect();
            assert_eq!(
                text,
                said.replace(if said.contains("d-2") { "`" } else { "" }, "")
            );
        }
    }
}
