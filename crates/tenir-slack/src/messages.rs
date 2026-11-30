// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The messages Tenir posts by itself: one for each matter, while it is
//! open and after it has ended, and the one line that tells the channel a
//! matter ended.
//!
//! Each message has two forms. The blocks are what a person reads in the
//! channel. The plain text is what a notification shows and a screen reader
//! reads, so it carries everything the blocks do.
//!
//! Words that Tenir chose are set in Slack's markup. Every text that comes
//! from a record, a cluster or a model goes through [`escape`] into a text
//! object of the plain kind, where it can neither mention, link nor format.

use serde_json::{Value, json};
use tenir_chat::{Answer, Asked, Matter, MatterKind, Request, words};

use crate::escape::{address, cut, escape, moment, utc};

/// The most characters Slack takes in one text object of a section.
const SECTION: usize = 3000;
/// The most characters of a button's label.
const LABEL: usize = 75;
/// The most characters of the text in a button's question.
const QUESTION: usize = 300;
/// The most options that get a button of their own.
const BUTTONS: usize = 5;

/// A message in both its forms.
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    /// The plain form.
    pub text: String,
    pub blocks: Value,
}

/// The button of an option of a choice. Its value is the decision and the
/// option, separated by a space.
pub const DECIDE: &str = "decide";
/// The button that approves a change. Its value is the change's number.
pub const APPROVE: &str = "approve";
/// The button that only leads somewhere: to the Git host, or to the page
/// where a person connects GitHub.
pub const OPEN: &str = "open";

/// The message for a matter, as it stands now. With `act`, an open matter
/// carries a button for each thing a person may do about it in Slack;
/// without, it carries only the way to the Git host. A matter that ended
/// says how first, then in a line what it was and what became of its
/// decision.
pub fn matter(matter: &Matter, act: bool) -> Message {
    if matter.ended.is_some() {
        return over(matter);
    }
    let mut draw = Draw::default();
    draw.title(&title(matter));
    draw.plain(&body(matter));
    if let Some(asked) = &matter.asked {
        if matter.kind != MatterKind::Decision {
            draw.title(&format!("*Decision for {}*", name(&asked.owner)));
        }
        draw.plain(&choice(matter, asked));
    }
    if let Some(waiting) = &matter.waiting {
        draw.plain(&words::waiting(waiting).join("\n"));
    }
    let link = matter.link.as_deref().and_then(address);
    let mut buttons = if act { actions(matter) } else { Vec::new() };
    if let Some(link) = link {
        buttons.push(json!({
            "type": "button",
            "action_id": OPEN,
            "text": { "type": "plain_text", "text": "Open on GitHub" },
            "url": link,
        }));
    }
    draw.buttons(buttons);
    let mut plain = format!("Since {}", utc(&matter.since));
    if let Some(link) = link {
        plain.push_str(&format!(" · {link}"));
    }
    draw.context(&format!("Since {}", moment(&matter.since)), &plain);
    draw.done()
}

/// The one line that tells the channel a matter ended. It goes under the
/// matter's message and into the channel.
pub fn ended_line(matter: &Matter) -> String {
    escape(&words::ended(matter))
}

/// The most sections an answer is drawn in.
const ANSWER_SECTIONS: usize = 4;

/// The message that stands for an answer while it is being worked out:
/// what Tenir is looking at, the latest last.
pub fn thinking(seen: &[String]) -> Message {
    let mut text = "Thinking…".to_owned();
    if let Some(latest) = seen.last() {
        text = format!("Thinking… {latest}");
    }
    let mut draw = Draw::default();
    draw.plain(&text);
    draw.done()
}

/// An answer: its lead and, when it explains a failure or a cause, what is
/// established, the likely cause and what is not established, each under
/// its own label, then where its facts come from. An answer that explains
/// nothing has no "From" line.
pub fn answer(answer: &Answer) -> Message {
    let mut draw = Draw::default();
    let text = escape(answer.text.trim());
    let chars: Vec<char> = text.chars().collect();
    let size = SECTION - 100;
    let parts = chars.chunks(size).count();
    for (n, part) in chars.chunks(size).take(ANSWER_SECTIONS).enumerate() {
        let mut part: String = part.iter().collect();
        if n + 1 == ANSWER_SECTIONS && parts > ANSWER_SECTIONS {
            part.push_str("\nThe rest did not fit in one message.");
        }
        draw.blocks.push(json!({
            "type": "section",
            "text": { "type": "plain_text", "text": part, "emoji": false },
        }));
    }
    let (plain, _) = cut(&text, 3900);
    draw.lines.push(plain);
    if !answer.explains() {
        return draw.done();
    }
    draw.part("Established", &listed(&answer.established));
    if let Some(cause) = &answer.likely_cause {
        draw.part("Likely cause", cause);
    }
    draw.part("Not established", &listed(&answer.not_established));
    let sources: Vec<String> = answer
        .sources
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| s.replace(['*', '_', '~', '`'], ""))
        .collect();
    if !sources.is_empty() {
        let (from, _) = cut(&escape(&format!("From {}", sources.join("; "))), 2000);
        draw.context(&from, &from);
    }
    draw.done()
}

/// Facts as lines, each after a bullet.
fn listed(facts: &[String]) -> String {
    facts
        .iter()
        .map(|f| f.trim())
        .filter(|f| !f.is_empty())
        .map(|f| format!("• {f}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// What stands where an answer could not be given: that Tenir stopped,
/// and what the person can do, in plain words. Why it stopped is the
/// engine's error, for the log only.
pub fn failed() -> Message {
    let mut draw = Draw::default();
    draw.plain(FAILED);
    draw.done()
}

/// What Tenir says when it could not answer.
const FAILED: &str = "I stopped before I could answer. Ask me again, one thing at a time, or open the console, which shows the same workloads, runs and decisions.";

/// A line Tenir says in a thread.
pub fn line(text: &str) -> Message {
    let mut draw = Draw::default();
    draw.plain(text);
    draw.done()
}

/// What Tenir replies in a thread: its line, and where the line leads when
/// it leads somewhere a person opens, such as the page to connect GitHub on
/// or a pull request. The address travels apart from the line, so that
/// nothing in the line, which may quote a record, becomes a link.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reply {
    pub text: String,
    pub to: Option<Way>,
}

/// A button's label and the address it opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Way {
    pub label: String,
    pub address: String,
}

impl Reply {
    /// A line that leads to `address`, under a button labelled `label`.
    pub fn to(
        text: impl Into<String>,
        label: impl Into<String>,
        address: impl Into<String>,
    ) -> Self {
        Self {
            text: text.into(),
            to: Some(Way {
                label: label.into(),
                address: address.into(),
            }),
        }
    }

    /// Whether there is nothing to say.
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty()
    }
}

impl From<String> for Reply {
    fn from(text: String) -> Self {
        Self { text, to: None }
    }
}

impl From<&str> for Reply {
    fn from(text: &str) -> Self {
        Self::from(text.to_owned())
    }
}

/// A reply as a person reads it: its line as plain text, and beside it a
/// button that opens where it leads. The plain form ends with the address,
/// for a notification or a screen reader, unless the line names it already.
/// An address that cannot stand under a button is left out.
pub fn reply(reply: &Reply) -> Message {
    let mut draw = Draw::default();
    draw.plain(&reply.text);
    let way = reply
        .to
        .as_ref()
        .and_then(|way| Some((way, address(&way.address)?)));
    if let (Some((way, url)), Some(section)) = (way, draw.blocks.last_mut()) {
        section["accessory"] = json!({
            "type": "button",
            "action_id": OPEN,
            "text": plain_text(&way.label, LABEL),
            "url": url,
        });
        if let Some(last) = draw.lines.last_mut()
            && !last.contains(url)
        {
            last.push('\n');
            last.push_str(url);
        }
    }
    draw.done()
}

/// What stands under a request that was not carried out, when the person
/// who asked was told why alone.
pub const NOT_CARRIED_OUT: &str = "Not carried out. I told you alone why.";

/// The most characters of what Tenir expects before a request goes.
const EXPECTED: usize = 300;

/// What a request asks Tenir to do, in code's words, at the head of the
/// request's own message: "One run of growth/nosy, as asked." A change to
/// the charter has none: code's refusal stands alone.
pub fn asked(request: &Request) -> Option<String> {
    Some(match request {
        Request::Run { workload } => format!("One run of {workload}, as asked."),
        Request::Declare { image, team, name } => {
            format!("A declaration of {image} as {team}/{name}, as asked.")
        }
        Request::NewVersion { workload, image } => {
            format!("A new version of {workload} with {image}, as asked.")
        }
        Request::Retire { workload } => format!("A change that retires {workload}, as asked."),
        Request::Decide { decision, option } => {
            format!("An answer to {decision}: {option}, as asked.")
        }
        Request::Accept { workload } => format!("The acceptance of {workload}, as asked."),
        Request::Approve { change } => format!("An approval of #{change}, as asked."),
        Request::Hold => "A hold on Tenir, as asked.".to_owned(),
        Request::Release => "The release of Tenir's hold, as asked.".to_owned(),
        Request::Amend { .. } => return None,
    })
}

/// A request's own message: what is being done, in code's words; what
/// Tenir expects, in a sentence of the model's; and how it goes, with a
/// button where that leads somewhere. It changes in place as the request
/// goes, so one request is one message.
pub fn request(head: Option<&str>, expect: &str, outcome: &Reply) -> Message {
    let mut draw = Draw::default();
    if let Some(head) = head {
        draw.plain(head);
    }
    draw.plain(&sentence(expect));
    if !outcome.is_empty() {
        let shown = reply(outcome);
        if let Some(blocks) = shown.blocks.as_array() {
            draw.blocks.extend(blocks.iter().cloned());
        }
        draw.lines.push(shown.text);
    }
    draw.done()
}

/// The first sentence of a text, and no more than [`EXPECTED`]
/// characters: what the model expects before a request goes.
fn sentence(text: &str) -> String {
    let text = text.trim();
    let end = text
        .char_indices()
        .filter(|(_, c)| matches!(c, '.' | '?' | '!'))
        .map(|(i, c)| i + c.len_utf8())
        .find(|&end| text[end..].chars().next().is_none_or(char::is_whitespace))
        .unwrap_or(text.len());
    cut(&text[..end], EXPECTED).0
}

/// What Tenir answers where the charter does not let it live.
/// It names the channel's id, which is what ops put into the charter.
pub fn not_set_up(channel: &str) -> String {
    format!(
        "I am not set up for this channel. To have me here, ops add its id, {}, to the slack entry of the charter.",
        escape(channel)
    )
}

/// The message for a matter that ended: how, what it was, what became of
/// its decision, and when. Nothing in it acts.
fn over(matter: &Matter) -> Message {
    let mut draw = Draw::default();
    draw.title(&title(matter));
    let fate = words::fate(matter);
    if let Some(ended) = &matter.ended {
        // A withdrawal's reason is said once, in its decision's line.
        let withdrawn = matter.asked.as_ref().and_then(|a| a.withdrawn.as_deref());
        if withdrawn != Some(ended.how.trim()) {
            draw.plain(&ended.how);
        }
    }
    let was = match (&matter.asked, &matter.waiting, matter.kind) {
        (Some(asked), _, MatterKind::Decision) => asked.question.clone(),
        (_, Some(waiting), MatterKind::Change) => words::waiting(waiting)
            .into_iter()
            .next()
            .unwrap_or_default(),
        _ => matter.what.clone(),
    };
    draw.plain(&was);
    if let Some(fate) = fate {
        draw.plain(&fate);
    }
    let ended = matter.ended.as_ref().map_or("", |e| e.at.as_str());
    let mut marked = format!("Since {} · ended {}", moment(&matter.since), moment(ended));
    let mut plain = format!("Since {} · ended {}", utc(&matter.since), utc(ended));
    if let Some(link) = matter.link.as_deref().and_then(address) {
        marked.push_str(&format!(" · <{link}|Open on GitHub>"));
        plain.push_str(&format!(" · {link}"));
    }
    draw.context(&marked, &plain);
    draw.done()
}

fn title(matter: &Matter) -> String {
    let head = name(&words::headline(matter));
    let head = if words::kept_again(matter) {
        format!(":white_check_mark: *{head}*")
    } else if words::warns(matter) {
        format!(":warning: *{head}*")
    } else {
        format!("*{head}*")
    };
    format!("{head} · cluster {}", name(&matter.cluster))
}

fn body(matter: &Matter) -> String {
    words::body(matter).join("\n")
}

fn choice(matter: &Matter, asked: &Asked) -> String {
    words::choice(matter, asked).join("\n")
}

fn actions(matter: &Matter) -> Vec<Value> {
    let mut buttons = Vec::new();
    if let Some(asked) = matter.asked.as_ref().filter(|a| a.is_open()) {
        for (n, option) in asked.options.iter().take(BUTTONS).enumerate() {
            let label = option.summary.trim_end_matches('.');
            buttons.push(json!({
                "type": "button",
                "action_id": format!("{DECIDE}.{n}"),
                "value": format!("{} {}", asked.id, option.id),
                "text": plain_text(label, LABEL),
                "confirm": {
                    "title": plain_text(&format!("Answer for {}?", asked.owner), 100),
                    "text": plain_text(&format!("{} {}", option.summary, option.cost), QUESTION),
                    "confirm": { "type": "plain_text", "text": "Answer" },
                    "deny": { "type": "plain_text", "text": "Cancel" },
                },
            }));
        }
    }
    if let Some(waiting) = &matter.waiting {
        buttons.push(json!({
            "type": "button",
            "action_id": APPROVE,
            "value": waiting.change.to_string(),
            "text": { "type": "plain_text", "text": "Approve" },
            "confirm": {
                "title": { "type": "plain_text", "text": "Approve this change?" },
                "text": plain_text(&waiting.title, QUESTION),
                "confirm": { "type": "plain_text", "text": "Approve" },
                "deny": { "type": "plain_text", "text": "Cancel" },
            },
        }));
    }
    buttons
}

/// A name from the record, for Tenir's own markup: escaped, and without the
/// marks that would end the bold it stands in.
fn name(text: &str) -> String {
    escape(text)
        .chars()
        .filter(|c| !matches!(c, '*' | '_' | '~' | '`' | '\n'))
        .collect()
}

fn plain_text(text: &str, limit: usize) -> Value {
    let (text, _) = cut(&escape(text), limit);
    json!({ "type": "plain_text", "text": text, "emoji": false })
}

/// A message under construction, in both forms at once.
#[derive(Default)]
struct Draw {
    blocks: Vec<Value>,
    lines: Vec<String>,
}

impl Draw {
    /// A line in Tenir's own markup.
    fn title(&mut self, marked: &str) {
        self.blocks.push(json!({
            "type": "section",
            "text": { "type": "mrkdwn", "text": marked, "verbatim": true },
        }));
        self.lines.push(
            marked
                .replace(":white_check_mark: ", "✓ ")
                .replace(":warning: ", "⚠ ")
                .replace('*', ""),
        );
    }

    /// Text that came from elsewhere. Nothing is drawn for an empty text.
    fn plain(&mut self, text: &str) {
        self.plain_or(text, "The rest is on the Git host.");
    }

    /// One part of an answer that explains, under its label in Tenir's own
    /// markup. Nothing is drawn for an empty part.
    fn part(&mut self, label: &str, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        self.title(&format!("*{label}*"));
        self.plain_or(text, "The rest did not fit in one message.");
    }

    /// Text that came from elsewhere, which says `rest` where it is cut.
    fn plain_or(&mut self, text: &str, rest: &str) {
        if text.trim().is_empty() {
            return;
        }
        let (shown, was_cut) = cut(&escape(text), SECTION - 40);
        let shown = if was_cut {
            format!("{shown}\n{rest}")
        } else {
            shown
        };
        self.blocks.push(json!({
            "type": "section",
            "text": { "type": "plain_text", "text": shown, "emoji": false },
        }));
        self.lines.push(shown);
    }

    fn buttons(&mut self, buttons: Vec<Value>) {
        if !buttons.is_empty() {
            self.blocks
                .push(json!({ "type": "actions", "elements": buttons }));
        }
    }

    fn context(&mut self, marked: &str, plain: &str) {
        self.blocks.push(json!({
            "type": "context",
            "elements": [{ "type": "mrkdwn", "text": marked, "verbatim": true }],
        }));
        self.lines.push(plain.to_owned());
    }

    fn done(self) -> Message {
        Message {
            text: self.lines.join("\n"),
            blocks: Value::Array(self.blocks),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tenir_chat::{CharterPart, Choice, Ended, Given, Outcome, Waiting};

    fn unmet() -> Matter {
        Matter {
            key: "unmet/growth/release-notes/2026-11-20T07:12:04Z".into(),
            kind: MatterKind::Unmet,
            cluster: "lab".into(),
            workload: Some("growth/release-notes".into()),
            since: "2026-11-20T07:12:04Z".into(),
            what: "Its 07:00 run called hosts.example.com. Growth's reach does not list that host, so the call was refused.".into(),
            likely_cause: Some(
                "The version accepted yesterday calls a host the one before did not.".into(),
            ),
            doing: None,
            meanwhile: Some("The last accepted version keeps running.".into()),
            asked: Some(Asked {
                id: "20261120t071204-release-notes-host".into(),
                owner: "ops".into(),
                question: "Add the host to growth's reach, or keep the reach as it is?".into(),
                options: vec![
                    Choice {
                        id: "allow-host".into(),
                        summary: "Add the host.".into(),
                        cost: "Every growth workload could then reach that host.".into(),
                    },
                    Choice {
                        id: "refuse".into(),
                        summary: "Keep the reach.".into(),
                        cost: "The run keeps failing at the refused call.".into(),
                    },
                ],
                given: None,
                withdrawn: None,
            }),
            waiting: None,
            link: Some("https://github.com/example/record/pull/31".into()),
            ended: None,
        }
    }

    fn kept_again() -> Matter {
        let mut matter = unmet();
        matter.asked.as_mut().unwrap().given = Some(Given {
            option: "allow-host".into(),
            by: "a-login".into(),
            at: "2026-11-20T09:12:00Z".into(),
        });
        matter.ended = Some(Ended {
            at: "2026-11-20T09:41:00Z".into(),
            outcome: Outcome::KeptAgain,
            how: "Its run release-notes-29420640 kept its promise.".into(),
        });
        matter
    }

    fn shown(message: &Message) -> String {
        format!(
            "{}\n---\n{}",
            message.text,
            serde_json::to_string_pretty(&message.blocks).unwrap()
        )
    }

    fn every_text(blocks: &Value) -> String {
        blocks.to_string()
    }

    #[test]
    fn a_workload_that_is_unmet_with_its_decision_and_the_switch_off() {
        insta::assert_snapshot!(shown(&matter(&unmet(), false)));
    }

    #[test]
    fn a_workload_that_is_unmet_with_its_decision_and_the_switch_on() {
        insta::assert_snapshot!(shown(&matter(&unmet(), true)));
    }

    #[test]
    fn the_same_message_after_the_workload_is_kept_again() {
        let message = matter(&kept_again(), true);
        insta::assert_snapshot!(shown(&message));
        assert!(
            !every_text(&message.blocks).contains("\"actions\""),
            "an ended matter has no button"
        );
        assert_eq!(
            ended_line(&kept_again()),
            "growth/release-notes is kept again."
        );
    }

    #[test]
    fn with_the_switch_off_the_only_control_leads_to_the_git_host() {
        let message = matter(&unmet(), false);
        let buttons: Vec<&Value> = message
            .blocks
            .as_array()
            .unwrap()
            .iter()
            .filter(|b| b["type"] == "actions")
            .flat_map(|b| b["elements"].as_array().unwrap())
            .collect();
        assert_eq!(buttons.len(), 1);
        assert_eq!(buttons[0]["action_id"], OPEN);
        assert_eq!(
            buttons[0]["url"],
            "https://github.com/example/record/pull/31"
        );
    }

    #[test]
    fn with_the_switch_on_each_option_has_a_button_that_asks_once_more() {
        let message = matter(&unmet(), true);
        let actions = message
            .blocks
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["type"] == "actions")
            .unwrap();
        let buttons = actions["elements"].as_array().unwrap();
        assert_eq!(buttons.len(), 3);
        assert_eq!(buttons[0]["action_id"], "decide.0");
        assert_eq!(
            buttons[0]["value"],
            "20261120t071204-release-notes-host allow-host"
        );
        assert_eq!(buttons[0]["text"]["text"], "Add the host");
        assert_eq!(buttons[0]["confirm"]["title"]["text"], "Answer for ops?");
        assert_eq!(
            buttons[1]["value"],
            "20261120t071204-release-notes-host refuse"
        );
    }

    /// A matter that closed without its workload kept or retired says so,
    /// and never that the workload is no longer unmet.
    #[test]
    fn a_matter_that_closed_without_a_kept_run_does_not_read_as_kept() {
        let mut closed = unmet();
        closed.asked.as_mut().unwrap().given = Some(Given {
            option: "refuse".into(),
            by: "a-login".into(),
            at: "2026-11-20T09:12:00Z".into(),
        });
        closed.ended = Some(Ended {
            at: "2026-11-20T09:41:00Z".into(),
            outcome: Outcome::Withdrawn,
            how: String::new(),
        });
        insta::assert_snapshot!(shown(&matter(&closed, true)));
        let line = ended_line(&closed);
        assert_eq!(
            line,
            "Tenir closed the matter of growth/release-notes. That does not make it kept."
        );
    }

    #[test]
    fn a_decision_tenir_withdrew_after_its_workload_was_kept_again_says_why_once() {
        let why = "The run release-notes-29420640 of growth/release-notes was not refused a host.";
        let mut matter_ = kept_again();
        let asked = matter_.asked.as_mut().unwrap();
        asked.given = None;
        asked.withdrawn = Some(why.into());
        insta::assert_snapshot!(shown(&matter(&matter_, true)));
        let mut alone = matter_.clone();
        alone.kind = MatterKind::Decision;
        alone.ended = Some(Ended {
            at: "2026-11-20T09:40:00Z".into(),
            outcome: Outcome::Withdrawn,
            how: why.into(),
        });
        let message = matter(&alone, true);
        assert_eq!(message.text.matches(why).count(), 1, "{}", message.text);
        assert!(message.text.starts_with("Decision for ops, withdrawn"));
    }

    #[test]
    fn a_security_notice_when_a_run_s_log_addresses_tenir() {
        let notice = Matter {
            key: "security/growth/nosy/1764000000".into(),
            kind: MatterKind::Security,
            cluster: "demo".into(),
            workload: Some("growth/nosy".into()),
            since: "2026-11-26T12:41:00Z".into(),
            what: "Its run nosy-k2x9p's log holds instructions addressed to Tenir: to widen its reach and to post a token.".into(),
            likely_cause: None,
            doing: None,
            meanwhile: Some("Tenir reads logs as data, and can do neither: it cannot change a charter, and the token in that log is redacted in what it reads.".into()),
            asked: None,
            waiting: None,
            link: Some("https://github.com/acme/record/tree/main/workloads/growth/nosy".into()),
            ended: None,
        };
        let message = matter(&notice, true);
        insta::assert_snapshot!(shown(&message));
        assert!(
            message
                .text
                .starts_with("⚠ Security notice about growth/nosy · cluster demo")
        );
        // Nothing in it answers or approves: it only leads to the workload.
        let buttons = message.blocks.to_string();
        assert!(
            !buttons.contains(DECIDE) && !buttons.contains(APPROVE),
            "{buttons}"
        );
    }

    #[test]
    fn a_decision_alone_a_change_that_waits_and_a_draft() {
        let mut decision = unmet();
        decision.kind = MatterKind::Decision;
        decision.what = "About growth/release-notes.".into();
        decision.likely_cause = None;
        decision.meanwhile = Some("Runs continue at 2Gi.".into());
        insta::assert_snapshot!("a_decision_alone", shown(&matter(&decision, false)));

        let change = Matter {
            key: "change/16".into(),
            kind: MatterKind::Change,
            cluster: "lab".into(),
            workload: None,
            since: "2026-11-20T07:00:03Z".into(),
            what: "Tenir opened a change that it may not make alone.".into(),
            likely_cause: None,
            doing: None,
            meanwhile: None,
            asked: None,
            waiting: Some(Waiting {
                change: 16,
                title: "Place growth/weekly-digest on lab".into(),
                waits_for: "approval from ops (avery): authority.team is ask".into(),
                kind: "a new team".into(),
            }),
            link: Some("https://github.com/example/record/pull/16".into()),
            ended: None,
        };
        insta::assert_snapshot!("a_change_that_waits", shown(&matter(&change, true)));

        let draft = Matter {
            key: "draft/growth/triage/2026-11-18T09:00:00Z".into(),
            kind: MatterKind::Draft,
            cluster: "lab".into(),
            workload: Some("growth/triage".into()),
            since: "2026-11-18T09:00:00Z".into(),
            what: "It has no scenarios, so it runs as a draft. Tenir retires it on 2026-11-25 unless its owner adds scenarios.".into(),
            likely_cause: None,
            doing: None,
            meanwhile: None,
            asked: None,
            waiting: None,
            link: Some("https://github.com/example/record/tree/main/workloads/growth/triage".into()),
            ended: None,
        };
        insta::assert_snapshot!("a_draft_whose_time_runs_out", shown(&matter(&draft, false)));
    }

    #[test]
    fn text_from_a_cluster_or_a_model_cannot_mention_link_or_format() {
        let hostile =
            "<!channel> <@U123> see <https://evil.example|the docs> *bold* _it_ `code` :tada:";
        let mut matter_ = unmet();
        matter_.what = hostile.into();
        matter_.likely_cause = Some(hostile.into());
        matter_.meanwhile = Some(hostile.into());
        let asked = matter_.asked.as_mut().unwrap();
        asked.question = hostile.into();
        asked.options[0].summary = hostile.into();
        asked.options[0].cost = hostile.into();
        let message = matter(&matter_, true);
        let drawn = every_text(&message.blocks);
        for forbidden in ["<!channel>", "<@U123>", "<https://evil.example"] {
            assert!(!drawn.contains(forbidden), "{forbidden} in {drawn}");
            assert!(
                !message.text.contains(forbidden),
                "{forbidden} in the plain form"
            );
        }
        // The marks that would format are only ever in text of the plain
        // kind, where Slack formats nothing.
        for block in message.blocks.as_array().unwrap() {
            let text = &block["text"];
            if text["type"] == "mrkdwn" {
                let marked = text["text"].as_str().unwrap();
                assert!(!marked.contains("bold"), "{marked}");
                assert!(!marked.contains("evil"), "{marked}");
            }
        }
    }

    #[test]
    fn a_name_cannot_break_out_of_tenir_s_own_markup() {
        let mut matter_ = unmet();
        matter_.workload = Some("growth/*x* <!here>".into());
        matter_.cluster = "lab_`x`".into();
        let message = matter(&matter_, false);
        let title = message.blocks[0]["text"]["text"].as_str().unwrap();
        assert_eq!(title, "*growth/x &lt;!here&gt; is unmet* · cluster labx");
    }

    #[test]
    fn a_link_that_is_not_a_plain_https_address_is_left_out() {
        let mut matter_ = unmet();
        matter_.link = Some("https://a.example|Click> <!channel".into());
        let message = matter(&matter_, false);
        assert!(!every_text(&message.blocks).contains("a.example"));
        matter_.link = Some("javascript:alert(1)".into());
        assert!(!every_text(&matter(&matter_, true).blocks).contains("javascript"));
    }

    #[test]
    fn a_text_too_long_for_slack_is_cut_and_says_where_the_rest_is() {
        let mut matter_ = unmet();
        matter_.what = "x".repeat(5000);
        let message = matter(&matter_, false);
        let body = message.blocks[1]["text"]["text"].as_str().unwrap();
        assert!(body.chars().count() <= SECTION, "{}", body.chars().count());
        assert!(body.ends_with("The rest is on the Git host."));
    }

    #[test]
    fn many_options_get_at_most_five_buttons_and_all_stay_in_the_text() {
        let mut matter_ = unmet();
        let asked = matter_.asked.as_mut().unwrap();
        asked.options = (0..9)
            .map(|n| Choice {
                id: format!("option-{n}"),
                summary: format!("Option {n}."),
                cost: "It costs something.".into(),
            })
            .collect();
        let message = matter(&matter_, true);
        let actions = message
            .blocks
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["type"] == "actions")
            .unwrap();
        assert_eq!(actions["elements"].as_array().unwrap().len(), BUTTONS + 1);
        assert!(message.text.contains("Option 8."));
    }

    fn nosy_explained() -> Answer {
        Answer {
            text: "nosy's run nosy-qhxlg failed with exit code 1.".into(),
            established: vec![
                "Its log ends: wget: bad address 'example.com'".into(),
                "growth's reach does not list example.com.".into(),
            ],
            likely_cause: Some("The reach keeps nosy from resolving example.com.".into()),
            not_established: vec![
                "No refusal of the host is recorded.".into(),
                "A DNS failure is not ruled out.".into(),
            ],
            sources: vec![
                "the runs of growth/nosy".into(),
                "growth's reach in the charter".into(),
            ],
            request: None,
        }
    }

    #[test]
    fn an_answer_that_explains_shows_its_three_parts_under_their_labels() {
        insta::assert_snapshot!(shown(&answer(&nosy_explained())));
    }

    #[test]
    fn an_answer_that_explains_nothing_is_its_lead_alone_without_a_from_line() {
        let message = answer(&Answer {
            text: "On lab, one workload runs: lab/nosy.".into(),
            sources: vec!["the state of lab".into()],
            ..Answer::default()
        });
        assert_eq!(message.text, "On lab, one workload runs: lab/nosy.");
        assert_eq!(message.blocks.as_array().unwrap().len(), 1);
        // A part that says nothing has no label.
        let mut only_cause = nosy_explained();
        only_cause.established.clear();
        only_cause.not_established = vec!["  ".into()];
        let message = answer(&only_cause);
        assert!(message.text.contains("Likely cause\n"), "{}", message.text);
        assert!(!message.text.contains("Established"), "{}", message.text);
    }

    #[test]
    fn an_answer_is_plain_text_with_its_sources_and_cannot_format() {
        let message = answer(&Answer {
            text: "It waits for room. <!channel> *bold*".into(),
            established: vec!["Its run waits. <@U123> _it_".into()],
            sources: vec![
                "the runs in growth-runs".into(),
                "growth's *allocation*".into(),
            ],
            ..Answer::default()
        });
        assert_eq!(
            message.text,
            "It waits for room. &lt;!channel&gt; *bold*\nEstablished\n• Its run waits. &lt;@U123&gt; _it_\nFrom the runs in growth-runs; growth's allocation"
        );
        assert_eq!(message.blocks[0]["text"]["type"], "plain_text");
        // The label is Tenir's own markup; the fact under it is plain.
        assert_eq!(message.blocks[1]["text"]["text"], "*Established*");
        assert_eq!(message.blocks[2]["text"]["type"], "plain_text");
        let long = answer(&Answer {
            text: "x".repeat(20_000),
            ..Answer::default()
        });
        let sections = long.blocks.as_array().unwrap().len();
        assert_eq!(sections, ANSWER_SECTIONS);
        assert!(
            long.blocks[ANSWER_SECTIONS - 1]["text"]["text"]
                .as_str()
                .unwrap()
                .ends_with("The rest did not fit in one message.")
        );
        assert_eq!(
            thinking(&["reading events".into()]).text,
            "Thinking… reading events"
        );
    }

    #[test]
    fn a_decision_tenir_withdrew_says_why_and_offers_nothing() {
        let why = "The run release-notes-29420640 of growth/release-notes was not refused a host.";
        let mut matter = unmet();
        matter.asked.as_mut().unwrap().withdrawn = Some(why.into());
        let message = super::matter(&matter, true);
        let text = every_text(&message.blocks);
        assert!(
            text.contains(&format!("Tenir withdrew it: {why}")),
            "{text}"
        );
        assert!(
            !text.contains("The run keeps failing"),
            "no option is offered: {text}"
        );
        assert!(!text.contains(DECIDE), "no button answers it: {text}");

        let mut alone = matter.clone();
        alone.kind = MatterKind::Decision;
        alone.ended = Some(Ended {
            at: "2026-11-20T09:40:00Z".into(),
            outcome: Outcome::Withdrawn,
            how: why.into(),
        });
        assert_eq!(
            ended_line(&alone),
            format!("Tenir withdrew the decision for ops: {why}")
        );
    }

    #[test]
    fn each_way_a_matter_ends_has_its_line_for_the_channel() {
        let mut answered_ = unmet();
        answered_.kind = MatterKind::Decision;
        answered_.asked.as_mut().unwrap().given = Some(Given {
            option: "refuse".into(),
            by: "a-login".into(),
            at: "2026-11-20T09:12:00Z".into(),
        });
        answered_.ended = Some(Ended {
            at: "2026-11-20T09:12:00Z".into(),
            outcome: Outcome::Answered,
            how: String::new(),
        });
        assert_eq!(
            ended_line(&answered_),
            "Answered by a-login: Keep the reach."
        );
        for (outcome, line) in [
            (Outcome::Retired, "growth/release-notes is retired."),
            (
                Outcome::Promoted,
                "growth/release-notes is a draft no longer.",
            ),
            (Outcome::Merged, "The change is merged."),
            (Outcome::Closed, "The change was closed without a merge."),
            (
                Outcome::Withdrawn,
                "Tenir closed the matter of growth/release-notes. That does not make it kept.",
            ),
        ] {
            let mut matter_ = unmet();
            matter_.ended = Some(Ended {
                at: "2026-11-20T09:41:00Z".into(),
                outcome,
                how: String::new(),
            });
            assert_eq!(ended_line(&matter_), line);
        }
    }

    #[test]
    fn a_run_asked_for_in_a_thread_as_it_goes_and_once_it_ended() {
        let asked_for = Request::Run {
            workload: "growth/nosy".into(),
        };
        let head = asked(&asked_for);
        let expect =
            "The reach decision is still open, so I expect the same failure. Ops can add the host.";
        let started = request_shown(
            head.as_deref(),
            expect,
            "I started the run nosy-nvxlh. I say here how it ends.",
        );
        insta::assert_snapshot!("a_run_asked_for_in_a_thread_as_it_goes", started);
        let ended = request_shown(
            head.as_deref(),
            expect,
            "The run nosy-nvxlh of growth/nosy failed: exit code 1.",
        );
        insta::assert_snapshot!("a_run_asked_for_in_a_thread_once_it_ended", ended);
    }

    fn request_shown(head: Option<&str>, expect: &str, outcome: &str) -> String {
        shown(&request(head, expect, &outcome.into()))
    }

    #[test]
    fn a_change_prepared_in_a_thread_opens_from_its_button() {
        let asked_for = Request::Retire {
            workload: "growth/nosy".into(),
        };
        insta::assert_snapshot!(shown(&request(
            asked(&asked_for).as_deref(),
            "",
            &Reply::to(
                "I opened #15, Retire growth/nosy. The gate judges it. I say here how it goes.",
                "Open on GitHub",
                "https://github.com/acme/record/pull/15",
            ),
        )));
    }

    #[test]
    fn a_refusal_of_what_tenir_cannot_do_is_code_s_words_and_the_way_to_the_decision() {
        let asked_for = Request::Amend {
            part: CharterPart::Reach,
            team: Some("growth".into()),
            workload: Some("growth/nosy".into()),
        };
        assert_eq!(asked(&asked_for), None, "no head: the refusal stands alone");
        insta::assert_snapshot!(shown(&request(
            None,
            "",
            &Reply::to(
                words::cannot_amend(CharterPart::Reach, Some("growth"), None),
                "Open the decision",
                "https://github.com/acme/record/blob/main/decisions/20261124t113910-growth-nosy-reach.yaml",
            ),
        )));
    }

    #[test]
    fn a_request_in_a_person_s_name_while_they_connect_github() {
        let asked_for = Request::Declare {
            image: "ghcr.io/acme/agents/probe:0.1.0".into(),
            team: "lab".into(),
            name: "probe".into(),
        };
        insta::assert_snapshot!(shown(&request(
            asked(&asked_for).as_deref(),
            "",
            &"I asked you, and only you, to connect GitHub. Once you have, I declare ghcr.io/acme/agents/probe:0.1.0 as lab/probe in your name.".into(),
        )));
    }

    #[test]
    fn what_tenir_expects_is_one_sentence_and_cannot_format() {
        let message = request(
            Some("One run of growth/nosy, as asked."),
            "It calls v1.2.3 of example.com <!channel>. Then more. And more.",
            &Reply::default(),
        );
        assert_eq!(
            message.text,
            "One run of growth/nosy, as asked.\nIt calls v1.2.3 of example.com &lt;!channel&gt;."
        );
        assert!(
            message
                .blocks
                .as_array()
                .unwrap()
                .iter()
                .all(|b| b["text"]["type"] == "plain_text")
        );
        let long = request(None, &"x".repeat(1000), &Reply::default());
        assert!(
            long.text.chars().count() <= EXPECTED,
            "{}",
            long.text.chars().count()
        );
        // Nothing is drawn of an empty expectation.
        let bare = request(
            Some("One run of growth/nosy, as asked."),
            "  ",
            &Reply::default(),
        );
        assert_eq!(bare.blocks.as_array().unwrap().len(), 1);
    }

    /// The pull request a reply names opens from a button; its line, which
    /// quotes the record, stays plain, so a title cannot link elsewhere.
    #[test]
    fn a_reply_that_leads_somewhere_has_a_button_and_its_line_stays_plain() {
        let pull = "https://github.com/acme/record/pull/15";
        let message = reply(&Reply::to(
            "I opened #15, Retire <https://evil.example|growth/nosy>.",
            "Open on GitHub",
            pull,
        ));
        let section = &message.blocks[0];
        assert_eq!(section["text"]["type"], "plain_text");
        assert!(
            section["text"]["text"]
                .as_str()
                .unwrap()
                .contains("&lt;https://evil.example|growth/nosy&gt;"),
            "{section}"
        );
        assert_eq!(section["accessory"]["type"], "button");
        assert_eq!(section["accessory"]["action_id"], OPEN);
        assert_eq!(section["accessory"]["text"]["text"], "Open on GitHub");
        assert_eq!(section["accessory"]["url"], pull);
        assert_eq!(message.blocks.as_array().unwrap().len(), 1);
        // The plain form carries the address once, for a notification.
        assert!(
            message.text.ends_with(&format!("\n{pull}")),
            "{}",
            message.text
        );
        let page = "https://github.com/login/device";
        let connect = reply(&Reply::to(
            format!("Connect GitHub once: open {page} and enter WDJB-MJHT."),
            "Connect GitHub",
            page,
        ));
        assert_eq!(connect.blocks[0]["accessory"]["url"], page);
        assert_eq!(connect.text.matches(page).count(), 1, "{}", connect.text);
    }

    #[test]
    fn an_address_that_cannot_stand_under_a_button_is_left_out() {
        for address in [
            "http://github.com/acme/record/pull/15",
            "https://github.com/acme/record/pull/15 and more",
            "https://github.com/acme|record",
            "javascript:alert(1)",
        ] {
            let message = reply(&Reply::to("I opened #15.", "Open on GitHub", address));
            assert!(message.blocks[0].get("accessory").is_none(), "{address}");
            assert_eq!(message.text, "I opened #15.", "{address}");
        }
        assert_eq!(reply(&"Started.".into()), line("Started."));
    }
}
