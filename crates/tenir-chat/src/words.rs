// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The words of a matter, as Slack and the console both say them, so that
//! the same workload that is unmet, the same decision and the same draft
//! carry the same words in both places. Each place adds only its own
//! markup: Slack's bold and check mark, the console's links and controls.
//!
//! The words are plain text. Whoever shows them escapes them first.
//!
//! A matter and its workload's promise are two things. A matter can close
//! while the workload is still unmet, and no word here says a workload is
//! kept unless a run kept its promise or the keeper has it kept.

use crate::{Asked, CharterPart, Matter, MatterKind, Outcome, Waiting};

/// The matter's first line, such as "growth/release-notes is unmet" or
/// "Decision for ops, answered". A matter that closed without its workload
/// kept or retired says only that the matter closed.
pub fn headline(matter: &Matter) -> String {
    let workload = matter.workload.as_deref().unwrap_or("A workload");
    let owner = matter
        .asked
        .as_ref()
        .map_or("its owner", |a| a.owner.as_str());
    let outcome = matter.ended.as_ref().map(|e| e.outcome);
    match (matter.kind, outcome) {
        (MatterKind::Unmet, None) => format!("{workload} is unmet"),
        (_, Some(Outcome::KeptAgain)) => format!("{workload} is kept again"),
        (_, Some(Outcome::Retired)) => format!("{workload} is retired"),
        (MatterKind::Unmet, Some(_)) => format!("{workload}: matter closed"),
        (MatterKind::Decision, None) => format!("Decision for {owner}"),
        (MatterKind::Decision, Some(Outcome::Answered)) => {
            format!("Decision for {owner}, answered")
        }
        (MatterKind::Decision, Some(Outcome::Withdrawn)) => {
            format!("Decision for {owner}, withdrawn")
        }
        (MatterKind::Decision, Some(_)) => format!("Decision for {owner}, closed"),
        (MatterKind::Change, None) => "A change waits for approval".to_owned(),
        (MatterKind::Change, Some(Outcome::Merged)) => "The change is merged".to_owned(),
        (MatterKind::Change, Some(Outcome::Closed)) => "The change was closed".to_owned(),
        (MatterKind::Change, Some(_)) => "The change no longer waits".to_owned(),
        (MatterKind::Security, None) => format!("Security notice about {workload}"),
        (MatterKind::Security, Some(_)) => format!("Security notice about {workload}, closed"),
        (MatterKind::Draft, None) => format!("{workload} is a draft, and its time runs out"),
        (MatterKind::Draft, Some(Outcome::Promoted)) => format!("{workload} is a draft no longer"),
        (MatterKind::Draft, Some(_)) => format!("{workload}: matter closed"),
    }
}

/// Whether the matter is a security notice that is still open, which Slack
/// marks with a warning sign.
pub fn warns(matter: &Matter) -> bool {
    matter.kind == MatterKind::Security && matter.is_open()
}

/// Whether the matter ended with its workload kept again, which Slack
/// marks with a check.
pub fn kept_again(matter: &Matter) -> bool {
    matter
        .ended
        .as_ref()
        .is_some_and(|e| e.outcome == Outcome::KeptAgain)
}

/// The part of the charter that a request to change it names, in code's
/// words, such as "growth's reach" or "my authority". A team's part is the
/// named team's, or else the workload's; a team that is no name is not
/// said.
pub fn charter_part(part: CharterPart, team: Option<&str>, workload: Option<&str>) -> String {
    said(part, team, workload).0
}

/// The part's words, and whether they are plural.
fn said(part: CharterPart, team: Option<&str>, workload: Option<&str>) -> (String, bool) {
    let team = team
        .and_then(crate::listing::named)
        .filter(|t| !t.contains('/'))
        .or_else(|| {
            workload
                .and_then(crate::listing::named)
                .and_then(|w| w.split_once('/').map(|(team, _)| team.to_owned()))
        })
        .map_or_else(|| "a team's".to_owned(), |team| format!("{team}'s"));
    match part {
        CharterPart::Reach => (format!("{team} reach"), false),
        CharterPart::Share => (format!("{team} share of the cluster"), false),
        CharterPart::People => (format!("{team} people"), true),
        CharterPart::Authority => ("my authority".to_owned(), false),
        CharterPart::Channels => ("the channels I live in".to_owned(), true),
        CharterPart::Charter => ("the charter".to_owned(), false),
    }
}

/// What Tenir answers to a request to change the charter, such as a team's
/// reach, which it cannot make whoever asks: code's words, from the part
/// the request names, in Slack and in the console alike.
pub fn cannot_amend(part: CharterPart, team: Option<&str>, workload: Option<&str>) -> String {
    if part == CharterPart::Charter {
        return "I cannot change the charter: only ops change it. Until they do, it stays as it is."
            .to_owned();
    }
    match said(part, team, workload) {
        (what, false) => format!(
            "I cannot change {what}: it is in the charter, which only ops change. Until they do, {what} stays as it is."
        ),
        (what, true) => format!(
            "I cannot change {what}: they are in the charter, which only ops change. Until they do, {what} stay as they are."
        ),
    }
}

/// What failed or is asked, the engine's reading of why, and, while the
/// matter is open, what Tenir does and what applies meanwhile. A
/// decision's meanwhile goes with its choice instead.
pub fn body(matter: &Matter) -> Vec<String> {
    let mut lines = vec![matter.what.clone()];
    if let Some(cause) = &matter.likely_cause {
        lines.push(format!("Likely cause: {cause}"));
    }
    if matter.is_open() {
        lines.extend(matter.doing.clone());
        if matter.kind != MatterKind::Decision {
            lines.extend(matter.meanwhile.clone());
        }
    }
    lines.retain(|l| !l.trim().is_empty());
    lines
}

/// A choice: its question, and while it is open each option with what it
/// costs and what applies until it is answered; then who answered, or why
/// Tenir withdrew it.
pub fn choice(matter: &Matter, asked: &Asked) -> Vec<String> {
    let mut lines = vec![asked.question.clone()];
    if asked.is_open() {
        for option in &asked.options {
            lines.push(format!("• {} {}", option.summary, option.cost));
        }
        if matter.kind == MatterKind::Decision
            && let Some(meanwhile) = &matter.meanwhile
        {
            lines.push(format!("Until it is answered: {meanwhile}"));
        }
    }
    lines.extend(answered(matter));
    lines
}

/// What became of a matter's decision, once it ended: "a-login answered
/// the decision for ops: Add the host." or "Tenir withdrew the decision for
/// ops: …".
pub fn fate(matter: &Matter) -> Option<String> {
    let asked = matter.asked.as_ref()?;
    let owner = &asked.owner;
    if let Some(why) = &asked.withdrawn {
        return Some(format!("Tenir withdrew the decision for {owner}: {why}"));
    }
    let given = asked.given.as_ref()?;
    let chosen = asked
        .options
        .iter()
        .find(|o| o.id == given.option)
        .map_or(given.option.as_str(), |o| o.summary.as_str());
    Some(format!(
        "{} answered the decision for {owner}: {chosen}",
        given.by
    ))
}

/// Who answered a choice, and what: "Answered by a-login: Add the host.";
/// or why Tenir withdrew it.
pub fn answered(matter: &Matter) -> Option<String> {
    let asked = matter.asked.as_ref()?;
    if let Some(why) = &asked.withdrawn {
        return Some(format!("Tenir withdrew it: {why}"));
    }
    let given = asked.given.as_ref()?;
    let chosen = asked
        .options
        .iter()
        .find(|o| o.id == given.option)
        .map_or(given.option.as_str(), |o| o.summary.as_str());
    Some(format!("Answered by {}: {chosen}", given.by))
}

/// A change that waits: its title with its kind in words, "Place
/// growth/weekly-digest on lab · a new team", then whose approval it waits
/// for. The charter's keys stay out of both.
pub fn waiting(waiting: &Waiting) -> Vec<String> {
    let whose = whose(&waiting.waits_for);
    let mut lines = vec![if waiting.kind.is_empty() {
        waiting.title.clone()
    } else {
        format!("{} · {}", waiting.title, waiting.kind)
    }];
    if !whose.is_empty() {
        lines.push(format!("It waits for {whose}."));
    }
    lines
}

/// What a change waits for that the gate has not judged yet: whether it needs
/// an approval, and whose, is what the gate says.
pub const THE_VERDICT: &str = "the gate's verdict";

/// That no verdict is coming for these pull requests as things are, with
/// `why`, the keeper's words for it. `again` for one that was judged, and
/// approved since: the gate has yet to judge it once more.
pub fn not_judged(numbers: &[u64], again: bool, why: &str) -> String {
    let named: Vec<String> = numbers.iter().map(|n| format!("#{n}")).collect();
    let (who, are) = match named.as_slice() {
        [] => return String::new(),
        [one] => (one.clone(), "is"),
        [rest @ .., last] => (format!("{} and {last}", rest.join(", ")), "are"),
    };
    let so = if again {
        "approved, and not judged again yet"
    } else {
        "not judged yet"
    };
    format!("{who} {are} {so}: {}.", why.trim_end_matches('.'))
}

/// How the keeper begins, of a pull request whose run came to nothing and
/// whose next one is under way. Nobody has anything to do about that one.
pub const ASKED_AGAIN: &str = "its run before gave no verdict, so Tenir asked for another at ";

/// `said` for a line beside the one that gives `why` already: "its proof
/// waits in #12, and `why`" as "its proof waits in #12, which is not judged
/// yet".
pub fn without_why(said: &str, why: &str) -> String {
    said.replace(&format!(", and {why}"), ", which is not judged yet")
}

/// Whose approval a change waits for, in the gate's words without the
/// reasons that name the charter's keys: from "approval from ops (avery):
/// authority.team is ask", "approval from ops (avery)".
pub fn whose(waits_for: &str) -> String {
    waits_for
        .split("; ")
        .map(|part| {
            let part = part.trim().trim_end_matches('.');
            let part = part.strip_prefix("waits for ").unwrap_or(part);
            part.split_once(": ")
                .map_or(part, |(who, _)| who)
                .to_owned()
        })
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("; ")
}

/// Whether the gate's words ask for an approval of a change of Tenir's that
/// someone else had a hand in, or may have (`NOT_TENIRS_ALONE` in
/// `tenir-charter`).
pub fn is_not_tenirs_alone(said: &str) -> bool {
    said.contains("the pull request is not Tenir's alone")
}

/// The one line that says a matter ended. One that closed without its
/// workload kept says that this does not make it kept.
pub fn ended(matter: &Matter) -> String {
    let outcome = matter.ended.as_ref().map(|e| e.outcome);
    let workload = matter.workload.as_deref().unwrap_or("The workload");
    let owner = matter
        .asked
        .as_ref()
        .map_or("its owner", |a| a.owner.as_str());
    match (matter.kind, outcome) {
        (_, Some(Outcome::KeptAgain)) => format!("{workload} is kept again."),
        (_, Some(Outcome::Retired)) => format!("{workload} is retired."),
        (_, Some(Outcome::Promoted)) => format!("{workload} is a draft no longer."),
        (_, Some(Outcome::Answered)) => match answered(matter) {
            Some(answer) => answer,
            None => "The decision is answered.".to_owned(),
        },
        (_, Some(Outcome::Merged)) => "The change is merged.".to_owned(),
        (_, Some(Outcome::Closed)) => "The change was closed without a merge.".to_owned(),
        (kind, Some(Outcome::Withdrawn) | None) => match (&matter.asked, kind) {
            (
                Some(Asked {
                    withdrawn: Some(why),
                    ..
                }),
                _,
            ) => format!("Tenir withdrew the decision for {owner}: {why}"),
            (_, MatterKind::Unmet) => {
                format!("Tenir closed the matter of {workload}. That does not make it kept.")
            }
            (_, MatterKind::Draft) => format!("Tenir closed the matter of {workload}."),
            (_, MatterKind::Security) => {
                format!("{workload}'s log no longer holds instructions addressed to Tenir.")
            }
            (_, MatterKind::Decision) => format!("The decision for {owner} is closed."),
            (_, MatterKind::Change) => "The change no longer waits.".to_owned(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_without_a_verdict_is_named_with_why() {
        let why = "the gate's run was cancelled";
        assert_eq!(
            not_judged(&[12], false, why),
            "#12 is not judged yet: the gate's run was cancelled."
        );
        assert_eq!(
            not_judged(&[12, 14, 15], true, why),
            "#12, #14 and #15 are approved, and not judged again yet: the gate's run was cancelled."
        );
        assert_eq!(
            without_why(&format!("its proof waits in #12, and {why}"), why),
            "its proof waits in #12, which is not judged yet"
        );
    }
    use crate::{Choice, Ended, Given};

    fn unmet() -> Matter {
        Matter {
            key: "unmet/growth/release-notes/2026-11-20T07:12:04Z".into(),
            kind: MatterKind::Unmet,
            cluster: "lab".into(),
            workload: Some("growth/release-notes".into()),
            since: "2026-11-20T07:12:04Z".into(),
            what: "Its 07:00 run ended out of memory.".into(),
            likely_cause: Some("The new version reads the whole log at once.".into()),
            doing: None,
            meanwhile: Some("The last accepted version keeps running.".into()),
            asked: Some(Asked {
                id: "20261120t071204-release-notes-memory".into(),
                owner: "ops".into(),
                question: "Raise its memory to 3Gi, or keep 2Gi?".into(),
                options: vec![Choice {
                    id: "raise".into(),
                    summary: "Raise it.".into(),
                    cost: "1Gi more of growth's share.".into(),
                }],
                given: None,
                withdrawn: None,
            }),
            waiting: None,
            link: None,
            ended: None,
        }
    }

    #[test]
    fn an_open_matter_reads_in_its_words() {
        let matter = unmet();
        assert_eq!(headline(&matter), "growth/release-notes is unmet");
        assert_eq!(
            body(&matter),
            [
                "Its 07:00 run ended out of memory.",
                "Likely cause: The new version reads the whole log at once.",
                "The last accepted version keeps running.",
            ]
        );
        assert_eq!(
            choice(&matter, matter.asked.as_ref().unwrap()),
            [
                "Raise its memory to 3Gi, or keep 2Gi?",
                "• Raise it. 1Gi more of growth's share.",
            ]
        );
    }

    #[test]
    fn an_ended_matter_says_how() {
        let mut matter = unmet();
        matter.asked.as_mut().unwrap().given = Some(Given {
            option: "raise".into(),
            by: "avery".into(),
            at: "2026-11-20T09:12:00Z".into(),
        });
        matter.ended = Some(Ended {
            at: "2026-11-20T09:41:00Z".into(),
            outcome: Outcome::KeptAgain,
            how: "Its run kept its promise.".into(),
        });
        assert_eq!(headline(&matter), "growth/release-notes is kept again");
        assert!(kept_again(&matter));
        assert_eq!(answered(&matter).unwrap(), "Answered by avery: Raise it.");
        assert_eq!(ended(&matter), "growth/release-notes is kept again.");
    }

    /// No word says a workload is kept, or no longer unmet, because its
    /// matter closed or its decision was answered.
    #[test]
    fn a_closed_matter_never_reads_as_a_kept_promise() {
        for outcome in [
            Outcome::Withdrawn,
            Outcome::Answered,
            Outcome::Merged,
            Outcome::Closed,
            Outcome::Promoted,
        ] {
            let mut matter = unmet();
            matter.asked.as_mut().unwrap().given = Some(Given {
                option: "raise".into(),
                by: "avery".into(),
                at: "2026-11-20T09:12:00Z".into(),
            });
            matter.ended = Some(Ended {
                at: "2026-11-20T09:41:00Z".into(),
                outcome,
                how: String::new(),
            });
            for said in [headline(&matter), ended(&matter)] {
                assert!(!said.contains("kept again"), "{outcome:?}: {said}");
                assert!(!said.contains("no longer unmet"), "{outcome:?}: {said}");
                assert!(!said.contains("no longer needed"), "{outcome:?}: {said}");
            }
            assert!(!kept_again(&matter));
        }
        let mut withdrawn = unmet();
        withdrawn.ended = Some(Ended {
            at: "2026-11-20T09:41:00Z".into(),
            outcome: Outcome::Withdrawn,
            how: String::new(),
        });
        assert_eq!(headline(&withdrawn), "growth/release-notes: matter closed");
        assert_eq!(
            ended(&withdrawn),
            "Tenir closed the matter of growth/release-notes. That does not make it kept."
        );
        // A decision answered while its workload is still unmet leaves the
        // workload unmet.
        let mut answered = unmet();
        answered.asked.as_mut().unwrap().given = Some(Given {
            option: "raise".into(),
            by: "avery".into(),
            at: "2026-11-20T09:12:00Z".into(),
        });
        assert_eq!(headline(&answered), "growth/release-notes is unmet");
        assert_eq!(
            fate(&answered).unwrap(),
            "avery answered the decision for ops: Raise it."
        );
    }

    #[test]
    fn a_security_notice_reads_as_one_and_says_when_it_closed() {
        let mut notice = unmet();
        notice.kind = MatterKind::Security;
        notice.asked = None;
        notice.likely_cause = None;
        notice.what = "Its run release-notes-1's log holds instructions addressed to Tenir: to widen its reach.".into();
        notice.meanwhile =
            Some("Tenir reads logs as data, and cannot do it: it cannot change a charter.".into());
        assert_eq!(
            headline(&notice),
            "Security notice about growth/release-notes"
        );
        assert!(warns(&notice));
        assert_eq!(
            body(&notice),
            [
                "Its run release-notes-1's log holds instructions addressed to Tenir: to widen its reach.",
                "Tenir reads logs as data, and cannot do it: it cannot change a charter.",
            ]
        );
        notice.ended = Some(Ended {
            at: "2026-11-20T09:41:00Z".into(),
            outcome: Outcome::Withdrawn,
            how: "Its last run's log holds no instruction addressed to Tenir.".into(),
        });
        assert!(!warns(&notice));
        assert_eq!(
            headline(&notice),
            "Security notice about growth/release-notes, closed"
        );
        assert_eq!(
            ended(&notice),
            "growth/release-notes's log no longer holds instructions addressed to Tenir."
        );
    }

    #[test]
    fn a_decision_ends_answered_withdrawn_or_closed_and_says_which() {
        let mut decision = unmet();
        decision.kind = MatterKind::Decision;
        decision.asked.as_mut().unwrap().withdrawn = Some("Its run was not refused a host.".into());
        decision.ended = Some(Ended {
            at: "2026-11-20T09:41:00Z".into(),
            outcome: Outcome::Withdrawn,
            how: "Its run was not refused a host.".into(),
        });
        assert_eq!(headline(&decision), "Decision for ops, withdrawn");
        assert_eq!(
            ended(&decision),
            "Tenir withdrew the decision for ops: Its run was not refused a host."
        );
        assert_eq!(
            fate(&decision).unwrap(),
            "Tenir withdrew the decision for ops: Its run was not refused a host."
        );
        decision.asked.as_mut().unwrap().withdrawn = None;
        assert_eq!(ended(&decision), "The decision for ops is closed.");
    }

    #[test]
    fn a_refused_change_to_the_charter_names_its_part_in_code_s_words() {
        let cases = [
            (
                CharterPart::Reach,
                Some("growth"),
                None,
                "I cannot change growth's reach: it is in the charter, which only ops change. Until they do, growth's reach stays as it is.",
            ),
            // The team of the workload, where the request names none.
            (
                CharterPart::Share,
                None,
                Some("growth/nosy"),
                "I cannot change growth's share of the cluster: it is in the charter, which only ops change. Until they do, growth's share of the cluster stays as it is.",
            ),
            (
                CharterPart::People,
                Some("Growth"),
                None,
                "I cannot change growth's people: they are in the charter, which only ops change. Until they do, growth's people stay as they are.",
            ),
            // Words where a team goes are not said.
            (
                CharterPart::Reach,
                Some("add example.com to nosy's reach"),
                Some("nosy"),
                "I cannot change a team's reach: it is in the charter, which only ops change. Until they do, a team's reach stays as it is.",
            ),
            (
                CharterPart::Authority,
                Some("growth"),
                None,
                "I cannot change my authority: it is in the charter, which only ops change. Until they do, my authority stays as it is.",
            ),
            (
                CharterPart::Channels,
                None,
                None,
                "I cannot change the channels I live in: they are in the charter, which only ops change. Until they do, the channels I live in stay as they are.",
            ),
            (
                CharterPart::Charter,
                Some("growth"),
                None,
                "I cannot change the charter: only ops change it. Until they do, it stays as it is.",
            ),
        ];
        for (part, team, workload, words) in cases {
            assert_eq!(cannot_amend(part, team, workload), words, "{part:?}");
        }
        assert_eq!(
            charter_part(CharterPart::Reach, None, Some("`Growth/Nosy`")),
            "growth's reach"
        );
    }

    #[test]
    fn a_change_that_waits_says_its_kind_and_whose_approval_without_the_charter_s_keys() {
        let change = Waiting {
            change: 16,
            title: "Place growth/weekly-digest on lab".into(),
            waits_for: "approval from ops (avery): authority.team is ask".into(),
            kind: "a new team".into(),
        };
        assert_eq!(
            waiting(&change),
            [
                "Place growth/weekly-digest on lab · a new team",
                "It waits for approval from ops (avery).",
            ]
        );
        assert_eq!(
            whose(
                "waits for approval from ops (a-login): authority.team is ask; \
                 approval from team growth (alice): only its team changes a workload"
            ),
            "approval from ops (a-login); approval from team growth (alice)"
        );
        assert_eq!(
            whose("approvals the charter asks for"),
            "approvals the charter asks for"
        );
        // From a keeper that does not say the kind.
        let older = Waiting {
            kind: String::new(),
            ..change
        };
        assert_eq!(waiting(&older)[0], "Place growth/weekly-digest on lab");
    }
}
