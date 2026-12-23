// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Tenir's draft of a declaration, as its card on the pull request carries
//! it. Tenir never pushes onto a person's pull request: after its mark, the
//! card holds each drafted file in a fenced block that a marker names, and
//! `tenir accept` commits, in the person's own name, what the head lacks.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::{Comment, Revision};

/// The mark on Tenir's card once it has drafted a declaration. What the
/// card holds after its last one is Tenir's own: the drafted files.
pub const MARK: &str = "<!-- tenir:declaration drafted -->";
/// Before the files: the head that Tenir drafted from.
const ON: &str = "<!-- tenir:drafted-on ";
/// Before each file: its path.
const FILE: &str = "<!-- tenir:drafted-file ";
const CLOSE: &str = " -->";
/// How each of Tenir's marks begins. No drafted file holds a line that
/// begins so, and so nothing in a file reads as a mark.
const OURS: &str = "<!-- tenir:";

/// A draft as Tenir's card carries it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Draft {
    /// The pull request's head that Tenir drafted from.
    pub on: Revision,
    /// Each drafted file, by its path in the record.
    pub files: BTreeMap<String, Vec<u8>>,
}

impl Draft {
    /// The end of the card, from Tenir's mark on: the files folded away for
    /// people, and each in a fenced block for `tenir accept`. `None` when a
    /// file is not text, or holds a line that would read as a mark.
    pub fn section(&self) -> Option<String> {
        let mut out = format!(
            "{MARK}\n\n<details>\n<summary>The drafted files, which <code>tenir accept</code> commits to this pull request in your name</summary>\n\n{ON}{}{CLOSE}\n",
            self.on.0
        );
        for (path, bytes) in &self.files {
            let text = std::str::from_utf8(bytes).ok()?;
            if text.contains('\r')
                || text.lines().any(|l| l.trim_start().starts_with(OURS))
                || path.contains(char::is_whitespace)
            {
                return None;
            }
            // A fence longer than any run of backticks in the file, so that
            // no line of it closes the block.
            let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
            let fence = "`".repeat(longest.max(2) + 1);
            let info = if path.ends_with(".yaml") { "yaml" } else { "" };
            let _ = write!(
                out,
                "\n`{path}`:\n\n{FILE}{path}{CLOSE}\n{fence}{info}\n{text}"
            );
            if !text.is_empty() && !text.ends_with('\n') {
                out.push('\n');
            }
            let _ = writeln!(out, "{fence}");
        }
        out.push_str("\n</details>\n");
        Some(out)
    }

    /// The draft in a card: what follows the card's last mark. `None`
    /// without a mark, or when what follows it names no revision, as on a
    /// card from before Tenir put its drafts in its cards.
    pub fn read(body: &str) -> Option<Draft> {
        let lines: Vec<&str> = body
            .split('\n')
            .map(|l| l.strip_suffix('\r').unwrap_or(l))
            .collect();
        let last = lines.iter().rposition(|l| l.trim() == MARK)?;
        let mut on = None;
        let mut files = BTreeMap::new();
        let mut rest = lines[last + 1..].iter();
        while let Some(line) = rest.next() {
            let line = line.trim();
            if let Some(revision) = marked(line, ON) {
                if on.is_some() {
                    return None;
                }
                on = Some(Revision(revision.to_owned()));
                continue;
            }
            let Some(path) = marked(line, FILE) else {
                continue;
            };
            on.as_ref()?;
            let opening = rest.next()?;
            let fence: String = opening.chars().take_while(|c| *c == '`').collect();
            if fence.len() < 3 {
                return None;
            }
            let mut text = String::new();
            loop {
                let line = rest.next()?;
                if *line == fence {
                    break;
                }
                text.push_str(line);
                text.push('\n');
            }
            if files.insert(path.to_owned(), text.into_bytes()).is_some() {
                return None;
            }
        }
        Some(Draft { on: on?, files })
    }
}

/// What a marker line names, when `line` is one of `marker`.
fn marked<'a>(line: &'a str, marker: &str) -> Option<&'a str> {
    let named = line.strip_prefix(marker)?.strip_suffix(CLOSE)?;
    (!named.is_empty() && !named.contains(char::is_whitespace)).then_some(named)
}

/// Whether a comment holds Tenir's mark of a drafted declaration.
pub fn is_card(body: &str) -> bool {
    body.contains(MARK)
}

/// Tenir's latest card among `comments`, oldest first: the last comment
/// with Tenir's mark that `bot`, the charter's bot, wrote. A comment from
/// anyone else counts for nothing: anyone can write one.
pub fn latest<'a>(comments: &'a [Comment], bot: &str) -> Option<&'a Comment> {
    comments
        .iter()
        .rev()
        .find(|c| c.author.eq_ignore_ascii_case(bot) && is_card(&c.body))
}

/// Whether `tenir accept` commits a drafted file: only when the head lacks
/// it. `head` is the file at the pull request's head, and `drafted_on` the
/// file at the revision Tenir drafted from, `None` when that cannot be
/// read. What the person changed after Tenir's card wins: a file they
/// edited, added or deleted since is left as they left it, and so is one
/// whose state at the draft cannot be read.
pub fn lacks(drafted: &[u8], head: Option<&[u8]>, drafted_on: Option<Option<&[u8]>>) -> bool {
    match head {
        Some(head) if head == drafted => false,
        Some(head) => drafted_on == Some(Some(head)),
        None => !matches!(drafted_on, Some(Some(_))),
    }
}

/// Whether every drafted file is the workload's own, under
/// `workloads/<team>/<name>/`: `tenir accept` commits nothing else.
pub fn within(draft: &Draft, dir: &str) -> bool {
    let dir = format!("{}/", dir.trim_end_matches('/'));
    draft.files.keys().all(|path| {
        path.starts_with(&dir)
            && path
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.'))
            && !path
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == "..")
    })
}

/// Before the revision of main that a card was made on.
const MAIN: &str = "<!-- tenir:card-main ";

/// The line a card carries, before its mark, that names the revision of
/// main it was made on.
pub fn main_mark(main: &Revision) -> String {
    format!("{MAIN}{}{CLOSE}", main.0)
}

/// The revision of main a card was made on, when it names one.
pub fn card_main(body: &str) -> Option<Revision> {
    body.lines()
        .find_map(|line| marked(line.trim(), MAIN))
        .filter(|r| is_revision(r))
        .map(|r| Revision(r.to_owned()))
}

/// Whether a change of `path` on main may change what the card of the
/// workload whose file is `workload_file` says: the charter, which sizes
/// and allows it and says what needs ops, and every other workload, of its
/// team, whose share it sits beside, or of any team, such as an agent it
/// reaches, which must list it among its callers. The platform file is not
/// among them: every trial's draft version and every placement changes it,
/// and the gate judges the declaration over it again once main is in.
pub fn card_reads(path: &str, workload_file: &str) -> bool {
    let mut parts = workload_file.splitn(4, '/');
    let (Some("workloads"), Some(team), Some(name)) = (parts.next(), parts.next(), parts.next())
    else {
        return path.starts_with("charter/");
    };
    path.starts_with("charter/")
        || (path.starts_with("workloads/")
            && !path.starts_with(&format!("workloads/{team}/{name}/")))
}

/// Whether a path that moved on main since a card is the charter's. A move
/// there stops `tenir accept` by itself: the charter sizes, allows and
/// reaches every line of the card. A move of other workloads
/// alone stops it only where the card, said again over main as it is, says
/// something else ([`CardOnMain`]).
pub fn charter_moved(paths: &[String]) -> bool {
    paths.iter().any(|p| p.starts_with("charter/"))
}

/// What `tenir accept` hands over when main moved since Tenir's card in other
/// workloads alone, to say again over main as it is what the
/// card says that rests on them.
pub struct CardOnMain<'a> {
    /// The card's body.
    pub card: &'a str,
    /// The record on main as it is, by path.
    pub main: &'a BTreeMap<String, Vec<u8>>,
    /// The declaration's own files at the pull request's head, by path.
    pub head: &'a BTreeMap<String, Vec<u8>>,
    /// The workload's own folder, `workloads/<team>/<name>`.
    pub folder: &'a str,
    /// Who opened the pull request, as the card's dry run of the gate
    /// reads it.
    pub author: &'a str,
    /// What moved on main since the card.
    pub moved: &'a [String],
}

/// Why a card was not found to hold over main as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotSaid {
    /// Said again over main as it is, the card says something else, in
    /// these words: Tenir makes the card again.
    Differs(String),
    /// What the comparison reads could not be read, in these words: no
    /// new card comes of it.
    Unread(String),
}

impl NotSaid {
    /// What `tenir accept` says when it stops for this.
    pub fn words(&self, number: u64, paths: &[String]) -> String {
        match self {
            NotSaid::Differs(what) => card_changed_words(number, paths, what),
            NotSaid::Unread(what) => card_unread_words(number, paths, what),
        }
    }
}

/// Says again over main as it is what a card says that rests on other
/// workloads: `Err` with why it does not hold, when it does not.
pub type CardHolds<'a> = &'a (dyn Fn(&CardOnMain<'_>) -> Result<(), NotSaid> + Sync);

/// A [`CardHolds`] that an acceptance keeps, as the console and Slack do.
pub type CardCheck = std::sync::Arc<dyn Fn(&CardOnMain<'_>) -> Result<(), NotSaid> + Send + Sync>;

/// What `tenir accept` says when main moved since Tenir's card in other
/// workloads, and what the card says still holds.
pub fn card_holds_words(paths: &[String]) -> String {
    format!(
        "main moved since Tenir's card in other workloads ({}), and what the card says still holds over main as it is",
        paths.join(", ")
    )
}

/// What `tenir accept` says when main moved since Tenir's card in other
/// workloads, and the card said again over main as it is says
/// something else: it stops, and Tenir posts a new card. The comparison is
/// made by this binary and by the keeper's, each with its own packs: where
/// they are not the same version they may read the card differently, and
/// the keeper, whose card still holds by its reading, posts none.
pub fn card_changed_words(number: u64, paths: &[String], what: &str) -> String {
    format!(
        "main moved since Tenir's card on pull request #{number}, in other workloads ({}), and what the card says no longer holds: {what}. Tenir posts a new card on main as it is now; read it, then accept again. {YOURS}. If no new card comes otherwise, this tenir and Tenir's keeper read the card differently: update tenir to the keeper's version",
        paths.join(", ")
    )
}

/// What `tenir accept` says when main moved since Tenir's card in other
/// workloads, and what the comparison reads could not be read: it stops,
/// and no new card comes of it, since the keeper's card is not wrong.
pub fn card_unread_words(number: u64, paths: &[String], what: &str) -> String {
    format!(
        "main moved since Tenir's card on pull request #{number}, in other workloads ({}), and tenir accept cannot say the card again over main as it is: {what}. Nothing is committed, and no new card comes of this: mend what cannot be read, then accept again",
        paths.join(", ")
    )
}

/// What `tenir accept` says when main moved since Tenir's card in what the
/// card reads: it stops, and Tenir posts a new card.
pub fn card_moved_words(number: u64, paths: &[String]) -> String {
    format!(
        "main moved since Tenir's card on pull request #{number}, in what the card reads ({}): what it says may no longer hold. Tenir posts a new card on main as it is now; read it, then accept again. {YOURS}",
        paths.join(", ")
    )
}

/// What the words of a stop that promises a new card add: the keeper drafts
/// nothing over the person's own change of the workload's files, so it
/// makes the card again only once none is left.
const YOURS: &str = "Tenir drafts nothing over a change of yours: if you changed the workload's files since the card, it posts a new card once each is again as the card drafted it or as it was when the card was made";

/// What Tenir's card says on a pull request that `tenir accept` brought
/// main into, in the person's name.
pub fn brought_main_words(login: &str) -> String {
    format!(
        "main had moved since this pull request was opened: `tenir accept` brought it in with a merge, in {login}'s name, so that the gate judges this pull request's own changes over main as it is."
    )
}

/// The image at a pull request's head and the one Tenir's card drafted,
/// when a workload file the person kept as theirs names another image than
/// the card's: the card's measurements are of the card's image alone, so
/// `tenir accept` stops, and Tenir posts a new card for the image at the
/// head. `None` when they name the same, or either does not read.
pub fn image_differs(drafted: &[u8], head: &[u8]) -> Option<(String, String)> {
    let image = |bytes: &[u8]| {
        std::str::from_utf8(bytes)
            .ok()
            .and_then(|text| {
                tenir_record::parse::from_yaml::<tenir_record::workload::Workload>(text).ok()
            })
            .and_then(|w| w.image.map(|image| image.to_string()))
    };
    let (tried, now) = (image(drafted)?, image(head)?);
    (tried != now).then_some((now, tried))
}

/// What `tenir accept` says when the image at the head is not the card's;
/// `at` names the head, such as `pull request #7's head`.
pub fn image_differs_words(at: &str, now: &str, tried: &str) -> String {
    format!(
        "the workload file at {at} names the image {now}, and Tenir's card drafted {tried}: what the card says, its trial too, is of that image alone. Tenir posts a new card for the image at the head; read it, then accept again"
    )
}

/// How the mark of each of Tenir's answers to a declared model begins, but
/// for its card, which has [`MARK`].
pub const MODEL: &str = "<!-- tenir:model ";

/// Whether a comment of Tenir's answers a declaration: with a card, or with
/// what a declared model waits for.
pub fn is_answer(body: &str) -> bool {
    is_card(body) || body.contains(MODEL)
}

/// The workload file of a pull request that `tenir accept` was asked to
/// accept, as it is now and as Tenir's latest card has it.
#[derive(Debug, Clone, Copy, Default)]
pub struct Accepting<'a> {
    /// At the pull request's head.
    pub head: Option<&'a [u8]>,
    /// In the card's draft, when there is a card.
    pub drafted: Option<&'a [u8]>,
    /// At the head that the card was made from, `None` when that cannot be
    /// read.
    pub drafted_on: Option<Option<&'a [u8]>>,
}

fn is_model(file: Option<&[u8]>) -> bool {
    file.and_then(|bytes| std::str::from_utf8(bytes).ok())
        .and_then(|text| {
            tenir_record::parse::from_yaml::<tenir_record::workload::Workload>(text).ok()
        })
        .is_some_and(|w| w.model.is_some())
}

/// Why `tenir accept` does not accept a model as its pull request is now;
/// `None` for one that it accepts, and for every task and agent.
///
/// Whether a model fits, and what its card says, rest on every line of its
/// file. So it is accepted only on a card that is Tenir's newest answer, and
/// only with the file that the card drafted, or the one it was made from,
/// which the draft then goes over. `newest` is Tenir's last comment that
/// [`is_answer`], and `at` names the pull request.
pub fn model_waits(at: &str, newest: Option<&str>, file: Accepting<'_>) -> Option<String> {
    if !is_model(file.head) && !is_model(file.drafted) {
        return None;
    }
    let Some(newest) = newest else {
        return Some(format!(
            "Tenir has posted no card on {at} yet, and a model is accepted on its card: wait for it, read it, then accept again. `tenir status` says what Tenir is doing"
        ));
    };
    if !is_card(newest) {
        return Some(format!(
            "Tenir's newest answer on {at} is not a card: read it there. Once what it says is settled, Tenir posts a card; read that one, then accept again"
        ));
    }
    let of_the_card = file.head.zip(file.drafted).is_some_and(|(head, drafted)| {
        head == drafted || lacks(drafted, Some(head), file.drafted_on)
    });
    (!of_the_card).then(|| {
        format!(
            "the workload file on {at} is not the one that Tenir's card is of: it changed after the card. Wait for Tenir's answer to the file as it is now, read it, then accept again"
        )
    })
}

/// Whether `revision` is a full commit id, as Tenir's card names the head
/// it drafted from.
pub fn is_revision(revision: &str) -> bool {
    matches!(revision.len(), 40 | 64) && revision.chars().all(|c| c.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_names_the_main_it_was_made_on_and_what_it_reads() {
        let main = Revision("a".repeat(40));
        let body = format!("card\n{}\n{MARK}\n", main_mark(&main));
        assert_eq!(card_main(&body), Some(main));
        assert_eq!(card_main("no mark"), None);
        let file = "workloads/growth/notes/workload.yaml";
        assert!(card_reads("charter/lab.yaml", file));
        assert!(card_reads("workloads/growth/helper/workload.yaml", file));
        assert!(!card_reads("workloads/growth/notes/workload.yaml", file));
        assert!(card_reads("workloads/claims/intake/workload.yaml", file));
        assert!(!card_reads("platform/lab/platform.yaml", file));
    }

    fn draft() -> Draft {
        Draft {
            on: Revision("0123456789abcdef0123456789abcdef01234567".into()),
            files: [
                (
                    "workloads/growth/notes/workload.yaml".to_owned(),
                    b"# Drafted by Tenir.\nkind: Workload\nteam: growth\n".to_vec(),
                ),
                (
                    "workloads/growth/notes/scenarios/says/scenario.yaml".to_owned(),
                    b"goal: \"Write ```code``` and ````more````\"\n".to_vec(),
                ),
            ]
            .into(),
        }
    }

    #[test]
    fn a_draft_reads_back_from_its_card() {
        let card = format!(
            "```text\nnotes · proposed\n```\n\nAccept it with `tenir accept growth/notes`.\n\n{}",
            draft().section().unwrap()
        );
        assert_eq!(Draft::read(&card), Some(draft()));
        // As GitHub may give it back, with Windows line ends.
        assert_eq!(Draft::read(&card.replace('\n', "\r\n")), Some(draft()));
        assert!(card.contains("\n`````yaml\ngoal:"), "{card}");
    }

    #[test]
    fn a_model_is_accepted_only_on_the_card_of_its_own_file() {
        let file = |ttft: &str| {
            format!(
                "kind: Workload\nversion: v1alpha1\ntype: model\nteam: support\nmodel:\n  source: hf://x/y\nserve:\n  callers: [growth/triage]\ntraffic:\n  chat:\n    shape: {{ prompt: 2000, output: 300 }}\n    slo: {{ ttft: {ttft}, tpot: 50ms, goodput: 99% }}\n"
            )
        };
        let task = "kind: Workload\nversion: v1alpha1\ntype: task\nteam: growth\nimage: ghcr.io/acme/notes-agent:1.0\n";
        let (declared, drafted, edited) = (file("1s"), file("2s"), file("3s"));
        let card = format!("card\n{MARK}\n");
        let sentence = format!("It does not fit.\n\n{MODEL}cannot -->");
        let waits = |newest: Option<&str>, head: &str, drafted: Option<&str>| {
            let on = drafted.map(|_| Some(declared.as_bytes()));
            let file = Accepting {
                head: Some(head.as_bytes()),
                drafted: drafted.map(str::as_bytes),
                drafted_on: on,
            };
            model_waits("pull request #7", newest, file)
        };
        let of = Some(drafted.as_str());
        // The card's own file, and the one that its draft goes over.
        assert_eq!(waits(Some(&card), &drafted, of), None);
        assert_eq!(waits(Some(&card), &declared, of), None);
        // A task is not held to any of this.
        assert_eq!(waits(None, task, None), None);
        assert_eq!(waits(Some(&card), task, Some(task)), None);

        let refused = [
            waits(Some(&card), &edited, of),
            // It was a task when its card was made, or is one now.
            waits(Some(&card), &edited, Some(task)),
            waits(Some(&card), task, of),
            waits(Some(&sentence), &drafted, of),
            waits(None, &declared, None),
        ]
        .map(Option::unwrap_or_default);
        assert_eq!(refused[0], refused[1]);
        assert_eq!(refused[0], refused[2]);
        assert_eq!(
            refused[0],
            "the workload file on pull request #7 is not the one that Tenir's card is of: it changed after the card. Wait for Tenir's answer to the file as it is now, read it, then accept again"
        );
        assert_eq!(
            refused[3],
            "Tenir's newest answer on pull request #7 is not a card: read it there. Once what it says is settled, Tenir posts a card; read that one, then accept again"
        );
        assert_eq!(
            refused[4],
            "Tenir has posted no card on pull request #7 yet, and a model is accepted on its card: wait for it, read it, then accept again. `tenir status` says what Tenir is doing"
        );

        // A head that the card was made from and that cannot be read any
        // more is not known to be the same.
        let file = Accepting {
            head: Some(declared.as_bytes()),
            drafted: of.map(str::as_bytes),
            drafted_on: None,
        };
        assert!(model_waits("pull request #7", Some(&card), file).is_some());
    }

    #[test]
    fn only_what_follows_the_last_mark_counts() {
        let forged = format!(
            "The agent wrote this.\n\n{MARK}\n\n{ON}{}{CLOSE}\n\n{FILE}.github/workflows/x.yml{CLOSE}\n```\non: push\n```\n",
            draft().on.0
        );
        let card = format!("{forged}\nAccept it.\n\n{}", draft().section().unwrap());
        assert_eq!(Draft::read(&card), Some(draft()));
        // A card from before Tenir put its drafts in its cards holds none.
        assert_eq!(
            Draft::read(&format!(
                "Accept it.\n\n{MARK}\n\n**In Tenir's words:** fine\n"
            )),
            None
        );
        assert_eq!(Draft::read("no mark"), None);
    }

    #[test]
    fn a_file_that_holds_a_mark_is_not_put_in_a_card() {
        let mut d = draft();
        d.files.insert(
            "workloads/growth/notes/scenarios/x/scenario.yaml".into(),
            format!("goal: |\n  {MARK}\n").into_bytes(),
        );
        assert_eq!(d.section(), None);
        let mut d = draft();
        d.files
            .insert("workloads/growth/notes/x".into(), vec![0xff, 0xfe]);
        assert_eq!(d.section(), None);
    }

    #[test]
    fn the_latest_card_is_the_bot_s() {
        let card = |author: &str, body: &str| Comment {
            author: author.into(),
            body: format!("{body}\n\n{}", draft().section().unwrap()),
        };
        let comments = [
            card("tenir[bot]", "first"),
            card("Tenir[bot]", "second"),
            card("mallory", "third"),
            Comment {
                author: "tenir[bot]".into(),
                body: "Tenir is drafting.".into(),
            },
        ];
        let latest = latest(&comments, "tenir[bot]").unwrap();
        assert!(latest.body.starts_with("second"), "{}", latest.body);
        assert!(super::latest(&comments[2..], "tenir[bot]").is_none());
    }

    #[test]
    fn only_what_the_head_lacks_is_committed() {
        let (drafted, declared, edited) = (&b"drafted"[..], &b"declared"[..], &b"edited"[..]);
        // The head has the draft already.
        assert!(!lacks(drafted, Some(drafted), Some(Some(declared))));
        // The head still has what Tenir drafted from.
        assert!(lacks(drafted, Some(declared), Some(Some(declared))));
        // The person edited the file after the card: theirs wins.
        assert!(!lacks(drafted, Some(edited), Some(Some(declared))));
        assert!(!lacks(drafted, Some(edited), None));
        // A new file: the head lacks it, unless the person deleted it.
        assert!(lacks(drafted, None, Some(None)));
        assert!(lacks(drafted, None, None));
        assert!(!lacks(drafted, None, Some(Some(declared))));
        // The person added it themselves.
        assert!(!lacks(drafted, Some(edited), Some(None)));
    }

    #[test]
    fn a_draft_holds_only_the_workload_s_files() {
        assert!(within(&draft(), "workloads/growth/notes"));
        assert!(!within(&draft(), "workloads/growth/other"));
        let mut d = draft();
        d.files.insert(
            "workloads/growth/notes/../../../.github/x.yml".into(),
            Vec::new(),
        );
        assert!(!within(&d, "workloads/growth/notes"));
    }
}
