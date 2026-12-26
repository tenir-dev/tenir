// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What Tenir says of an action a person took: first what is so now, then
//! what is left to do. A command, the console and Slack say it in the same
//! words.
//!
//! An action changes nothing until its pull request is merged. On GitHub the
//! person merges it; on the local host it merges by itself. So the words
//! before the merge and the words after it are two sets, and neither passes
//! for the other. An action that the record says already opens nothing, and
//! [`crate::actions::Edit::Already`] has its words.

use tenir_githost::gate_run::GateRun;
use tenir_githost::{AlreadyOpen, Files, NewChange};
use tenir_record::Snapshot;
use tenir_record::decision::Decision;
use tenir_record::parse::from_yaml;
use tenir_record::values::WorkloadRef;
use tenir_record::workload::Workload;

use crate::actions::{PinTo, charter, serves_placed};

/// The words of one action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Said {
    /// What is so before the merge: "Tenir is not held on lab yet."
    now: String,
    /// What merging does, such as "To hold it".
    to: String,
    /// What stays so until the merge, such as "Tenir is not held on lab".
    stays: String,
    /// What Tenir may do or does until the merge.
    meanwhile: String,
    /// What is so once it is merged: "Tenir is held on lab."
    done: String,
    /// What follows from the merge, and when.
    then: Option<String>,
    /// Whether the action leaves a placed agent serving, merged or not.
    keeps_serving: bool,
}

/// The cluster the record's charter is for, when it is held.
fn held(record: &Snapshot) -> Option<String> {
    charter(record)
        .ok()
        .filter(|c| c.is_held())
        .map(|c| c.cluster.to_string())
}

fn cluster(record: &Snapshot) -> String {
    charter(record).map_or_else(|_| "this cluster".to_owned(), |c| c.cluster.to_string())
}

impl Said {
    fn new(stays: String, to: String, meanwhile: String, done: String) -> Self {
        Self {
            now: format!("{stays} yet."),
            to,
            stays,
            meanwhile,
            done,
            then: None,
            keeps_serving: false,
        }
    }

    pub fn hold(record: &Snapshot) -> Self {
        let cluster = cluster(record);
        Self {
            then: Some(
                "It changes nothing from its next pass on. Scheduled runs go on.".to_owned(),
            ),
            ..Self::new(
                format!("Tenir is not held on {cluster}"),
                "To hold it".to_owned(),
                format!("Until then Tenir can still change {cluster}."),
                format!("Tenir is held on {cluster}."),
            )
        }
    }

    pub fn release(record: &Snapshot) -> Self {
        let cluster = cluster(record);
        Self {
            now: format!("Tenir is still held on {cluster}."),
            then: Some(
                "It goes on from its next pass. Its open pull requests are built again, and need their approvals again."
                    .to_owned(),
            ),
            ..Self::new(
                format!("Tenir stays held on {cluster}"),
                "To release it".to_owned(),
                "Until then it changes nothing there.".to_owned(),
                format!("Tenir is released on {cluster}."),
            )
        }
    }

    pub fn pin(record: &Snapshot, pin: &PinTo) -> Self {
        let component = &pin.component;
        let at = pin.at();
        let (meanwhile, then) = match held(record) {
            Some(cluster) => (
                format!("Tenir is held on {cluster}, so it moves nothing there now."),
                format!("Tenir is held on {cluster}, and goes by the pin once ops release it."),
            ),
            None => (
                format!("Until then Tenir can still change {component}."),
                "Tenir goes by the pin from its next pass on.".to_owned(),
            ),
        };
        Self {
            then: Some(then),
            ..Self::new(
                format!("{component} is not pinned"),
                format!("To pin it {at}"),
                meanwhile,
                format!("{component} is pinned {at}."),
            )
        }
    }

    pub fn decide(record: &Snapshot, id: &str, option: &str) -> Self {
        let (meanwhile, then) = match held(record) {
            Some(cluster) => {
                let waits =
                    format!("Tenir is held on {cluster}, and acts on it only once ops release it.");
                (waits.clone(), waits)
            }
            None => (
                "Until then Tenir does not act on it.".to_owned(),
                "Tenir goes by it from its next pass on.".to_owned(),
            ),
        };
        Self {
            then: Some(then),
            ..Self::new(
                format!("{id} is not answered"),
                format!("To answer it with {option}"),
                meanwhile,
                format!("{id} is answered: {option}."),
            )
        }
    }

    pub fn retire(record: &Snapshot, workload: &WorkloadRef) -> Self {
        const NOT_YET: &str = "Tenir cannot yet take a placed agent off the platform";
        if serves_placed(record, workload) {
            return Self {
                now: format!("{workload} serves its callers, and {NOT_YET}."),
                to: "To delete its files".to_owned(),
                stays: format!("{workload} stays placed and keeps serving"),
                meanwhile: "Merged or not, it stays placed and keeps serving: its removal waits for retiring to be built.".to_owned(),
                done: format!(
                    "{workload} stays placed and keeps serving its callers: {NOT_YET}."
                ),
                then: Some(
                    "Its files are gone, and its status says its removal waits for retiring to be built."
                        .to_owned(),
                ),
                keeps_serving: true,
            };
        }
        let placed = record.platforms.values().any(|p| {
            p.workloads.iter().any(|w| w.workload == *workload)
                || p.agents.iter().any(|a| a.workload == *workload)
                || p.models.iter().any(|m| m.workload() == *workload)
        });
        let then = placed.then(|| match held(record) {
            Some(cluster) => format!(
                "Tenir is held on {cluster}, so it stays on the platform until ops release Tenir."
            ),
            None => "It stays on the platform until Tenir takes it off.".to_owned(),
        });
        let meanwhile = match (&then, held(record)) {
            (Some(waits), Some(_)) => waits.clone(),
            _ => "Until then it stays as it is.".to_owned(),
        };
        Self {
            then,
            ..Self::new(
                format!("{workload} is not retired"),
                "To retire it".to_owned(),
                meanwhile,
                format!("{workload} is retired."),
            )
        }
    }

    /// A new version of a workload: its image.
    pub fn new_version(workload: &WorkloadRef) -> Self {
        Self {
            now: format!("{workload} has not changed yet."),
            then: Some("Tenir proves the new version before it takes over.".to_owned()),
            ..Self::new(
                format!("{workload} does not change"),
                "To change it".to_owned(),
                "Until then it stays as it is.".to_owned(),
                format!("{workload} has a new version in the record."),
            )
        }
    }

    /// What a person who merges it themselves reads, once pull request
    /// `number` is open at `url`: the state, and the link that changes it.
    pub fn asked(&self, number: u64, url: Option<&str>) -> Vec<String> {
        let at = url
            .filter(|u| !u.is_empty())
            .map(|u| format!(": {u}"))
            .unwrap_or_default();
        let link = format!("{}, merge #{number}{at}", self.to);
        let rest = format!(
            "{} Merge #{number} yourself once the gate has passed.",
            self.meanwhile
        );
        if self.keeps_serving {
            vec![self.now.clone(), link, rest]
        } else {
            vec![format!("{} {link}", self.now), rest]
        }
    }

    /// What is so once pull request `number` is merged, and what follows.
    /// `whose` is the person it is named for, where others read it too.
    pub fn merged(&self, number: u64, whose: Option<&str>) -> Vec<String> {
        let pull = whose.map_or_else(|| format!("#{number}"), |who| format!("{who}'s #{number}"));
        let mut lines = vec![format!("{} {pull} is merged.", self.done)];
        lines.extend(self.then.clone());
        lines
    }

    /// What holds until pull request `number` is merged, in words that stay
    /// true on a page or in a thread that is read later.
    pub fn until(&self, number: u64) -> String {
        if self.keeps_serving {
            return format!(
                "{}, even once #{number} is merged: Tenir cannot yet take a placed agent off the platform.",
                self.stays
            );
        }
        format!("{} until #{number} is merged.", self.stays)
    }
}

/// The option an answer takes, in the decision's file as a request writes it.
fn answered(files: &Files) -> Option<String> {
    files.iter().find_map(|(path, text)| {
        path.starts_with("decisions/").then_some(())?;
        let text = String::from_utf8_lossy(text.as_deref()?);
        let decision: Decision = from_yaml(&text).ok()?;
        Some(decision.answer?.option.to_string())
    })
}

/// The workload that a declaration's file holds.
fn declared(files: &Files) -> Option<Workload> {
    files.iter().find_map(|(path, text)| {
        path.ends_with("/workload.yaml").then_some(())?;
        from_yaml(&String::from_utf8_lossy(text.as_deref()?)).ok()
    })
}

/// Whether `waits` declares all that `asked` does. Its team may have written
/// more in it since.
fn holds(waits: &Workload, asked: &Workload) -> bool {
    let callers = |w: &Workload| -> std::collections::BTreeSet<String> {
        let of = match (&w.model, &w.serve) {
            (Some(model), _) => model.callers.as_slice(),
            (None, Some(serve)) => serve.callers.as_slice(),
            (None, None) => &[],
        };
        of.iter().map(ToString::to_string).collect()
    };
    let source = |w: &Workload| w.model.as_ref().map(|m| m.source.to_string());
    let traffic = |w: &Workload| w.model.as_ref().map(|m| m.traffic.clone());
    waits.workload_type == asked.workload_type
        && waits.image == asked.image
        && source(waits) == source(asked)
        && callers(asked).is_subset(&callers(waits))
        && (traffic(asked) == Some(Default::default()) || traffic(waits) == traffic(asked))
}

/// Where a charter pins a component, in the file as a request writes it.
fn pinned(files: &Files, component: &str) -> Option<String> {
    files.iter().find_map(|(path, text)| {
        path.starts_with("charter/").then_some(())?;
        crate::actions::pinned(&String::from_utf8_lossy(text.as_deref()?), component)
    })
}

/// Why nothing was opened: a pull request from the same branch is open
/// already. It reads on after "Nothing was opened: " too.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{words}")]
pub struct WaitsAlready {
    pub number: u64,
    /// Whether that pull request asks for the same. When it asks for
    /// something else, what the person asked for now waits nowhere.
    pub same: bool,
    pub words: String,
}

/// What a person reads when they ask for what waits already in a pull
/// request: that it does, where, and what to do when they want something
/// else now. `change` is what they ask for, `login` who they are.
pub fn waits_already(change: &NewChange, open: &AlreadyOpen, login: &str) -> WaitsAlready {
    // The same is asked for, unless the two are read and differ, or a
    // declaration there cannot be read.
    let mut same = true;
    let words = waiting_words(change, open, login, &mut same);
    WaitsAlready {
        number: open.number,
        same,
        words,
    }
}

fn waiting_words(change: &NewChange, open: &AlreadyOpen, login: &str, same: &mut bool) -> String {
    let number = open.number;
    let at = open
        .url
        .as_deref()
        .filter(|u| !u.is_empty())
        .map(|u| format!(": {u}"))
        .unwrap_or_default();
    let merge = format!("Merge #{number} yourself once the gate has passed.");
    let by = if open.author.eq_ignore_ascii_case(login) || open.author.is_empty() {
        String::new()
    } else {
        format!(", opened by {}", open.author)
    };
    let mut branch = change.branch.split('/');
    let (kind, first, second) = (branch.next(), branch.next(), branch.next());
    match (kind, first, second) {
        (Some("decide"), Some(id), _) => match (answered(&open.files), answered(&change.files)) {
            (Some(waits), Some(asked)) if waits != asked => {
                *same = false;
                format!(
                    "your answer to {id} is already waiting in #{number}{by}, and it is {waits}, not {asked}{at}\nTo answer {asked} instead, close #{number} and answer again."
                )
            }
            (Some(waits), _) => format!(
                "your answer to {id}, {waits}, is already waiting in #{number}{by}{at}\n{merge}"
            ),
            (None, _) => {
                format!("your answer to {id} is already waiting in #{number}{by}{at}\n{merge}")
            }
        },
        (Some("retire"), Some(team), Some(name)) => format!(
            "the retirement of {team}/{name} is already waiting in #{number}{by}{at}\n{merge}"
        ),
        (Some("declare"), Some(team), Some(name)) => {
            match (declared(&open.files), declared(&change.files)) {
                (
                    Some(Workload {
                        image: Some(waits), ..
                    }),
                    Some(Workload {
                        image: Some(asked), ..
                    }),
                ) if waits != asked => {
                    *same = false;
                    format!(
                        "{team}/{name} is already declared in #{number}{by}, with the image {waits}, not {asked}{at}\nTo declare {asked} instead, change the image in #{number}, or close it and declare again."
                    )
                }
                (Some(waits), Some(asked)) if !holds(&waits, &asked) => {
                    *same = false;
                    format!(
                        "{team}/{name} is already declared in #{number}{by}, and its file there does not say all that you ask for now{at}\nTo declare it so, change its file in #{number}, or close it and declare again."
                    )
                }
                // Another image may wait there.
                (None, _) => {
                    *same = false;
                    format!(
                        "{team}/{name} is already declared in #{number}{by}, and its file there could not be read, so it may say something else than you ask for now{at}\nRead its file in #{number}, or run the same command again."
                    )
                }
                _ => format!(
                    "{team}/{name} is already declared in #{number}{by}{at}\nIt waits for its team to accept Tenir's draft: tenir accept {team}/{name}"
                ),
            }
        }
        (Some("hold"), Some(cluster), _) => format!(
            "your request to hold {cluster} is already waiting in #{number}{by}{at}\nTenir is not held on {cluster} until it is merged. {merge}"
        ),
        (Some("release"), Some(cluster), _) => format!(
            "your request to release {cluster} is already waiting in #{number}{by}{at}\nTenir stays held on {cluster} until it is merged. {merge}"
        ),
        (Some("pin"), Some(cluster), Some(component)) => {
            let read = |files: &Files| pinned(files, component);
            match (read(&open.files), read(&change.files)) {
                (Some(waits), Some(asked)) if waits != asked => {
                    *same = false;
                    format!(
                        "your pin of {component} on {cluster} is already waiting in #{number}{by}, and it is {waits}, not {asked}{at}\nTo pin it {asked} instead, close #{number} and pin it again."
                    )
                }
                _ => format!(
                    "your pin of {component} on {cluster} is already waiting in #{number}{by}{at}\n{component} is not pinned until it is merged. {merge}"
                ),
            }
        }
        _ => format!("{} is already open in #{number}{by}{at}", open.title),
    }
}

/// What a person reads after they opened something while the gate judges
/// nothing: why, in the host's words, and what to do. `None` for a gate that
/// goes about its work.
pub fn stands_still(gate: &GateRun) -> Option<String> {
    let words = gate.words();
    let mut first = words.chars();
    let said = first
        .next()
        .map(|c| format!("{}{}", c.to_uppercase(), first.as_str()))?;
    let next = gate.next(None);
    let next = if next.is_empty() {
        next
    } else {
        format!(" {next}.")
    };
    Some(format!("{said}.{next}"))
}

/// Who merges a pull request opened in a person's name.
pub const MERGE_IT_YOURSELF: &str = "Merge it on GitHub yourself once the gate has passed: Tenir merges only its own pull requests.";

/// What comes after a declaration: Tenir's draft, and the team's acceptance.
pub const ACCEPT_IT: &str =
    "Tenir drafts the rest of its file there. It is not placed before its team accepts that draft.";

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(name: &str) -> Snapshot {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/trees")
            .join(name);
        Snapshot::from_dir(&root).unwrap().0
    }

    fn lab(held: bool) -> Snapshot {
        let mut record = tree("materialised");
        if held {
            for charter in record.charters.values_mut() {
                charter.state = tenir_record::charter::CharterState::Held;
            }
        }
        record
    }

    const URL: &str = "https://github.com/acme/record/pull/12";

    fn both(said: &Said) -> (String, String) {
        (
            said.asked(12, Some(URL)).join("\n"),
            said.merged(12, None).join("\n"),
        )
    }

    /// The whole of what each action says, on GitHub before the merge and
    /// on the local host after it, held and not.
    #[test]
    fn each_action_says_first_what_is_so_and_then_what_is_left() {
        let pin = PinTo {
            component: "ax".into(),
            version: "28c414720e32".into(),
            until: Some("2027-01-31".into()),
            reason: None,
        };
        let notes = WorkloadRef::parse("growth/release-notes").unwrap();
        let (free, held) = (lab(false), lab(true));
        let cases = [
            (
                Said::hold(&free),
                "Tenir is not held on lab yet. To hold it, merge #12: https://github.com/acme/record/pull/12\nUntil then Tenir can still change lab. Merge #12 yourself once the gate has passed.",
                "Tenir is held on lab. #12 is merged.\nIt changes nothing from its next pass on. Scheduled runs go on.",
            ),
            (
                Said::release(&held),
                "Tenir is still held on lab. To release it, merge #12: https://github.com/acme/record/pull/12\nUntil then it changes nothing there. Merge #12 yourself once the gate has passed.",
                "Tenir is released on lab. #12 is merged.\nIt goes on from its next pass. Its open pull requests are built again, and need their approvals again.",
            ),
            (
                Said::pin(&free, &pin),
                "ax is not pinned yet. To pin it at 28c414720e32 until 2027-01-31, merge #12: https://github.com/acme/record/pull/12\nUntil then Tenir can still change ax. Merge #12 yourself once the gate has passed.",
                "ax is pinned at 28c414720e32 until 2027-01-31. #12 is merged.\nTenir goes by the pin from its next pass on.",
            ),
            (
                Said::pin(&held, &pin),
                "ax is not pinned yet. To pin it at 28c414720e32 until 2027-01-31, merge #12: https://github.com/acme/record/pull/12\nTenir is held on lab, so it moves nothing there now. Merge #12 yourself once the gate has passed.",
                "ax is pinned at 28c414720e32 until 2027-01-31. #12 is merged.\nTenir is held on lab, and goes by the pin once ops release it.",
            ),
            (
                Said::decide(&free, "20261120-growth-memory", "keep-limit"),
                "20261120-growth-memory is not answered yet. To answer it with keep-limit, merge #12: https://github.com/acme/record/pull/12\nUntil then Tenir does not act on it. Merge #12 yourself once the gate has passed.",
                "20261120-growth-memory is answered: keep-limit. #12 is merged.\nTenir goes by it from its next pass on.",
            ),
            (
                Said::decide(&held, "20261120-growth-memory", "keep-limit"),
                "20261120-growth-memory is not answered yet. To answer it with keep-limit, merge #12: https://github.com/acme/record/pull/12\nTenir is held on lab, and acts on it only once ops release it. Merge #12 yourself once the gate has passed.",
                "20261120-growth-memory is answered: keep-limit. #12 is merged.\nTenir is held on lab, and acts on it only once ops release it.",
            ),
            (
                Said::retire(&free, &notes),
                "growth/release-notes is not retired yet. To retire it, merge #12: https://github.com/acme/record/pull/12\nUntil then it stays as it is. Merge #12 yourself once the gate has passed.",
                "growth/release-notes is retired. #12 is merged.\nIt stays on the platform until Tenir takes it off.",
            ),
            (
                Said::retire(&held, &notes),
                "growth/release-notes is not retired yet. To retire it, merge #12: https://github.com/acme/record/pull/12\nTenir is held on lab, so it stays on the platform until ops release Tenir. Merge #12 yourself once the gate has passed.",
                "growth/release-notes is retired. #12 is merged.\nTenir is held on lab, so it stays on the platform until ops release Tenir.",
            ),
        ];
        for (said, asked, merged) in cases {
            let read = both(&said);
            assert_eq!(read.0, asked);
            assert_eq!(read.1, merged);
        }
    }

    fn open(change: &NewChange, author: &str) -> AlreadyOpen {
        AlreadyOpen {
            number: 42,
            url: Some("https://github.com/acme/record/pull/42".into()),
            title: change.title.clone(),
            author: author.into(),
            head: tenir_githost::Revision::default(),
            files: change.files.clone(),
        }
    }

    /// A person who answers twice reads that their answer waits already, and
    /// which one it is when they now ask for another.
    #[test]
    fn what_waits_already_is_named_with_the_way_to_change_it() {
        let id = "20261120-growth-memory";
        let record = tree("lab");
        let alice = tenir_record::values::Login::parse("alice").unwrap();
        let answer = |option: &str| {
            let at = tenir_record::values::Timestamp::now();
            crate::actions::decide(&record, &alice, id, option, at).unwrap()
        };
        let options: Vec<String> = record.decisions[&tenir_record::Id::new(id).unwrap()]
            .options
            .iter()
            .map(|o| o.id.to_string())
            .collect();
        let (one, other) = (answer(&options[0]), answer(&options[1]));
        let waits = open(&one, "alice");
        assert_eq!(
            waits_already(&one, &waits, "alice").words,
            format!(
                "your answer to {id}, {}, is already waiting in #42: https://github.com/acme/record/pull/42\nMerge #42 yourself once the gate has passed.",
                options[0]
            )
        );
        assert_eq!(
            waits_already(&other, &waits, "alice").words,
            format!(
                "your answer to {id} is already waiting in #42, and it is {0}, not {1}: https://github.com/acme/record/pull/42\nTo answer {1} instead, close #42 and answer again.",
                options[0], options[1]
            )
        );
        // Its file could not be read: which answer it is stays unsaid.
        let unread = AlreadyOpen {
            files: Files::new(),
            ..waits
        };
        assert!(
            waits_already(&other, &unread, "alice")
                .words
                .starts_with(&format!(
                    "your answer to {id} is already waiting in #42: https"
                ))
        );
        let (team, name) = (
            tenir_record::Name::new("growth").unwrap(),
            tenir_record::Name::new("notes").unwrap(),
        );
        let declares = |image: &str| crate::actions::declaration(image, &team, &name).unwrap();
        let first = declares("ghcr.io/acme/notes:1.0");
        // The same image, as an agent with a caller: that waits nowhere.
        let caller = tenir_record::agent::Caller::parse("growth/release-notes").unwrap();
        let agent = |callers: &[_]| {
            crate::actions::agent_declaration("ghcr.io/acme/notes:1.0", &team, &name, callers)
                .unwrap()
        };
        let (closed, called) = (agent(&[]), agent(&[caller]));
        for (asked, waits, same) in [
            (&closed, &first, false),
            (&called, &closed, false),
            (&closed, &called, true),
            (&called, &called, true),
        ] {
            let said = waits_already(asked, &open(waits, "alice"), "alice");
            assert_eq!(said.same, same, "{}", said.words);
        }
        assert_eq!(
            waits_already(&first, &open(&first, "bob"), "alice").words,
            "growth/notes is already declared in #42, opened by bob: https://github.com/acme/record/pull/42\nIt waits for its team to accept Tenir's draft: tenir accept growth/notes"
        );
        assert_eq!(
            waits_already(
                &declares("ghcr.io/acme/notes:2.0"),
                &open(&first, "alice"),
                "alice"
            )
            .words,
            "growth/notes is already declared in #42, with the image ghcr.io/acme/notes:1.0, not ghcr.io/acme/notes:2.0: https://github.com/acme/record/pull/42\nTo declare ghcr.io/acme/notes:2.0 instead, change the image in #42, or close it and declare again."
        );
        // Its file could not be read, or is no declaration any more: nobody
        // can say that it is the same.
        for files in [
            Files::new(),
            [(
                "workloads/growth/notes/workload.yaml".to_owned(),
                Some(b"image: [".to_vec()),
            )]
            .into(),
        ] {
            let unread = AlreadyOpen {
                files,
                ..open(&first, "alice")
            };
            let said = waits_already(&first, &unread, "alice");
            assert!(!said.same, "{}", said.words);
            assert_eq!(
                said.words,
                "growth/notes is already declared in #42, and its file there could not be read, so it may say something else than you ask for now: https://github.com/acme/record/pull/42\nRead its file in #42, or run the same command again."
            );
        }
        let retires = NewChange {
            branch: "retire/growth/notes/alice".into(),
            title: "Retire growth/notes".into(),
            body: String::new(),
            files: Files::new(),
        };
        assert_eq!(
            waits_already(&retires, &open(&retires, "alice"), "alice").words,
            "the retirement of growth/notes is already waiting in #42: https://github.com/acme/record/pull/42\nMerge #42 yourself once the gate has passed."
        );
    }

    /// A hold that waits is no hold: whoever asks again reads that the
    /// cluster is not held, and which pull request holds it.
    #[test]
    fn a_charter_s_change_that_waits_is_named_with_what_is_so_until_then() {
        use crate::actions;
        let ops = tenir_record::values::Login::parse("avery").unwrap();
        let (free, held) = (lab(false), lab(true));
        let pin = |version: &str| PinTo {
            component: "ax".into(),
            version: version.into(),
            until: None,
            reason: None,
        };
        let asks = |asked: anyhow::Result<actions::Edit>| asked.unwrap().change().unwrap();
        let hold = asks(actions::hold(&free, &ops));
        let release = asks(actions::release(&held, &ops));
        let one = asks(actions::pin(&free, &ops, &pin("68877621f9e2")));
        let other = asks(actions::pin(&free, &ops, &pin("1a2b3c4d5e6f")));
        let at = "https://github.com/acme/record/pull/42";
        for (asked, waits, same, words) in [
            (
                &hold,
                &hold,
                true,
                format!(
                    "your request to hold lab is already waiting in #42: {at}\nTenir is not held on lab until it is merged. Merge #42 yourself once the gate has passed."
                ),
            ),
            (
                &release,
                &release,
                true,
                format!(
                    "your request to release lab is already waiting in #42: {at}\nTenir stays held on lab until it is merged. Merge #42 yourself once the gate has passed."
                ),
            ),
            (
                &one,
                &one,
                true,
                format!(
                    "your pin of ax on lab is already waiting in #42: {at}\nax is not pinned until it is merged. Merge #42 yourself once the gate has passed."
                ),
            ),
            (
                &other,
                &one,
                false,
                format!(
                    "your pin of ax on lab is already waiting in #42, and it is at 68877621f9e2, not at 1a2b3c4d5e6f: {at}\nTo pin it at 1a2b3c4d5e6f instead, close #42 and pin it again."
                ),
            ),
        ] {
            let said = waits_already(asked, &open(waits, "avery"), "avery");
            assert_eq!((said.words, said.same), (words, same));
        }
    }

    #[test]
    fn a_workload_with_nothing_placed_is_retired_with_nothing_left_to_take_off() {
        let mut record = lab(false);
        record.platforms.clear();
        let notes = WorkloadRef::parse("growth/release-notes").unwrap();
        assert_eq!(
            Said::retire(&record, &notes).merged(9, None),
            ["growth/release-notes is retired. #9 is merged."]
        );
    }

    #[test]
    fn an_agent_that_serves_is_never_called_retired() {
        let helper = WorkloadRef::parse("growth/release-helper").unwrap();
        let said = Said::retire(&tree("agents-placed"), &helper);
        let (asked, merged) = both(&said);
        assert_eq!(
            asked,
            "growth/release-helper serves its callers, and Tenir cannot yet take a placed agent off the platform.\nTo delete its files, merge #12: https://github.com/acme/record/pull/12\nMerged or not, it stays placed and keeps serving: its removal waits for retiring to be built. Merge #12 yourself once the gate has passed."
        );
        assert_eq!(
            merged,
            "growth/release-helper stays placed and keeps serving its callers: Tenir cannot yet take a placed agent off the platform. #12 is merged.\nIts files are gone, and its status says its removal waits for retiring to be built."
        );
        for read in [asked, merged, said.until(12)] {
            assert!(!read.contains("is retired"), "{read}");
            assert!(read.contains("keeps serving"), "{read}");
        }
    }

    /// A page or a thread is read later too: its words name the pull
    /// request that ends them, and never say "yet".
    #[test]
    fn what_holds_until_the_merge_stays_true_when_it_is_read_later() {
        let notes = WorkloadRef::parse("growth/release-notes").unwrap();
        let (free, held) = (lab(false), lab(true));
        for (said, until) in [
            (
                Said::hold(&free),
                "Tenir is not held on lab until #12 is merged.",
            ),
            (
                Said::release(&held),
                "Tenir stays held on lab until #12 is merged.",
            ),
            (
                Said::decide(&free, "d-1", "raise"),
                "d-1 is not answered until #12 is merged.",
            ),
            (
                Said::retire(&free, &notes),
                "growth/release-notes is not retired until #12 is merged.",
            ),
            (
                Said::new_version(&notes),
                "growth/release-notes does not change until #12 is merged.",
            ),
        ] {
            assert_eq!(said.until(12), until);
        }
    }
}
