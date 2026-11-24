// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Making text harmless before it enters a message. Text from a cluster, a
//! record or a model could carry Slack's own markup: a mention of a channel
//! or a person, a link under other words, a date. Slack reads `&`, `<` and
//! `>` as that markup's control characters, so they go in as entities.
//!
//! Such text is also only ever placed in a text object of the plain kind,
//! where Slack applies no formatting. Both together mean it cannot mention,
//! link or format.

/// The text with Slack's three control characters as entities.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
    out
}

/// The text cut to at most `limit` characters, and whether it was cut. A
/// cut text ends in an ellipsis that counts towards the limit.
pub fn cut(text: &str, limit: usize) -> (String, bool) {
    if text.chars().count() <= limit {
        return (text.to_owned(), false);
    }
    let mut kept: String = text.chars().take(limit.saturating_sub(1)).collect();
    kept.truncate(kept.trim_end().len());
    kept.push('…');
    (kept, true)
}

/// An address that may stand under a link or a button: `https`, and
/// nothing in it that could end the link early or start other markup.
pub fn address(url: &str) -> Option<&str> {
    let safe = url.starts_with("https://")
        && !url
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | '|' | '&'));
    safe.then_some(url)
}

/// A moment written so that each reader sees it in their own time zone,
/// with the time in UTC for where Slack cannot draw it. A moment that is
/// not an RFC 3339 time comes back as escaped text.
pub fn moment(rfc3339: &str) -> String {
    let Ok(at) = rfc3339.parse::<jiff::Timestamp>() else {
        return escape(rfc3339);
    };
    format!(
        "<!date^{}^{{date_short_pretty}} at {{time}}|{}>",
        at.as_second(),
        utc(rfc3339)
    )
}

/// A moment in UTC, as plain text: `2026-11-20 07:12 UTC`. A moment that is
/// not an RFC 3339 time comes back as escaped text.
pub fn utc(rfc3339: &str) -> String {
    match rfc3339.parse::<jiff::Timestamp>() {
        Ok(at) => at.strftime("%Y-%m-%d %H:%M UTC").to_string(),
        Err(_) => escape(rfc3339),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mention_a_link_and_a_date_lose_their_brackets() {
        assert_eq!(
            escape("<!channel> see <https://evil.example|the docs> & <@U123> <!date^1^x|y>"),
            "&lt;!channel&gt; see &lt;https://evil.example|the docs&gt; &amp; &lt;@U123&gt; &lt;!date^1^x|y&gt;"
        );
    }

    #[test]
    fn text_that_is_already_escaped_is_escaped_again() {
        // What a log printed as `&lt;` shows as `&lt;`, not as a bracket.
        assert_eq!(escape("&lt;!here&gt;"), "&amp;lt;!here&amp;gt;");
    }

    #[test]
    fn a_long_text_is_cut_and_says_so() {
        assert_eq!(cut("short", 10), ("short".to_owned(), false));
        let (kept, was_cut) = cut("one two three four", 9);
        assert!(was_cut);
        assert_eq!(kept, "one two…");
        assert!(kept.chars().count() <= 9);
        let (kept, _) = cut("ééééé", 3);
        assert_eq!(kept, "éé…");
    }

    #[test]
    fn only_a_plain_https_address_may_stand_under_a_link() {
        assert_eq!(
            address("https://github.com/example/record/pull/31"),
            Some("https://github.com/example/record/pull/31")
        );
        for bad in [
            "http://github.com/x",
            "javascript:alert(1)",
            "https://a.example|Click here",
            "https://a.example> <!channel",
            "https://a.example/ x",
        ] {
            assert_eq!(address(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_moment_is_drawn_for_each_reader_s_time_zone() {
        assert_eq!(
            moment("2026-11-20T07:12:04Z"),
            "<!date^1795158724^{date_short_pretty} at {time}|2026-11-20 07:12 UTC>"
        );
        assert_eq!(utc("2026-11-20T09:12:04+02:00"), "2026-11-20 07:12 UTC");
        assert_eq!(moment("<!channel>"), "&lt;!channel&gt;");
    }
}
