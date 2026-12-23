// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What is open on a cluster beside what the keeper's last pass was about:
//! decisions, changes that wait for an approval, workloads that are unmet,
//! and changes that a person closed. The keeper's last pass alone never
//! says it, so `tenir status` and the console both add it, in these words.

/// What is open, as the keeper's report lists it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Open<'a> {
    /// The decisions under `decisions/` that nobody has answered.
    pub decisions: usize,
    /// The pull requests that wait for an approval.
    pub approvals: Vec<u64>,
    /// The workloads that are unmet, as `<team>/<name>`.
    pub unmet: Vec<&'a str>,
    /// The titles of Tenir's changes that a person closed without a merge.
    pub closed: Vec<&'a str>,
    /// Whether a decision is counted beside the one already said.
    more: bool,
}

/// Whether a text names the workload as a word of its own.
fn names(said: &str, workload: &str) -> bool {
    said.split(|c: char| c.is_whitespace() || matches!(c, ',' | ':' | ';' | '(' | ')'))
        .any(|word| word.trim_end_matches('.') == workload)
}

impl<'a> Open<'a> {
    pub fn new(
        decisions: usize,
        approvals: Vec<u64>,
        unmet: Vec<&'a str>,
        closed: Vec<&'a str>,
    ) -> Self {
        Self {
            decisions,
            approvals,
            unmet,
            closed,
            more: false,
        }
    }

    /// What is open beside what `said`, the words for the keeper's last
    /// pass, already says: `status` is that pass's, and `change` its pull
    /// request. Of a pass that read no record, nothing is counted: what the
    /// report lists then is from an earlier one.
    #[must_use]
    pub fn beside(mut self, status: &str, change: Option<u64>, said: &str) -> Self {
        match status {
            "starting" | "standby" | "noCharter" | "invalid" | "failed" | "" => {
                return Self::default();
            }
            "waiting" | "rebuilt" => self.approvals.retain(|n| Some(*n) != change),
            "heldBack" => {
                self.more = true;
                self.decisions = self.decisions.saturating_sub(1);
            }
            "declined" => self.closed.retain(|title| !said.contains(title)),
            _ => {}
        }
        self.unmet.retain(|w| !names(said, w));
        self
    }

    /// How many of each, such as "1 decision waits for an answer and 2
    /// workloads are unmet". None when nothing is open.
    pub fn words(&self) -> Option<String> {
        let more = if self.more { "more " } else { "" };
        let parts: Vec<String> = [
            (
                self.decisions,
                format!("{more}decision waits for an answer"),
                format!("{more}decisions wait for an answer"),
            ),
            (
                self.approvals.len(),
                "change waits for approval".to_owned(),
                "changes wait for approval".to_owned(),
            ),
            (
                self.unmet.len(),
                "workload is unmet".to_owned(),
                "workloads are unmet".to_owned(),
            ),
            (
                self.closed.len(),
                "change was closed without a merge".to_owned(),
                "changes were closed without a merge".to_owned(),
            ),
        ]
        .into_iter()
        .filter(|(count, _, _)| *count > 0)
        .map(|(count, one, several)| format!("{count} {}", if count == 1 { one } else { several }))
        .collect();
        match parts.as_slice() {
            [] => None,
            [one] => Some(one.clone()),
            [rest @ .., last] => Some(format!("{} and {last}", rest.join(", "))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_of_them_reads_as_naturally_as_three() {
        let said = |open: Open<'_>| open.words();
        assert_eq!(said(Open::default()), None);
        assert_eq!(
            said(Open::new(1, vec![], vec![], vec![])).unwrap(),
            "1 decision waits for an answer"
        );
        assert_eq!(
            said(Open::new(3, vec![], vec![], vec![])).unwrap(),
            "3 decisions wait for an answer"
        );
        assert_eq!(
            said(Open::new(1, vec![], vec!["growth/x"], vec![])).unwrap(),
            "1 decision waits for an answer and 1 workload is unmet"
        );
        assert_eq!(
            said(Open::new(2, vec![16], vec!["a/b", "a/c"], vec!["x", "y"])).unwrap(),
            "2 decisions wait for an answer, 1 change waits for approval, 2 workloads are unmet and 2 changes were closed without a merge"
        );
    }

    #[test]
    fn what_the_last_pass_says_is_not_counted_twice() {
        let open = || {
            Open::new(
                1,
                vec![16],
                vec!["growth/x", "growth/x-y"],
                vec!["Upgrade ax"],
            )
        };
        assert_eq!(
            open()
                .beside("waiting", Some(16), "waiting on #16, Place growth/x on lab")
                .words()
                .unwrap(),
            "1 decision waits for an answer, 1 workload is unmet and 1 change was closed without a merge"
        );
        // A change just opened is not yet said to wait for anyone.
        assert!(
            open()
                .beside(
                    "opened",
                    Some(16),
                    "Tenir opened a change: #16, Upgrade ax."
                )
                .words()
                .unwrap()
                .contains("1 change waits for approval")
        );
        assert!(
            !open()
                .beside("declined", None, "A change was closed: Upgrade ax.")
                .words()
                .unwrap()
                .contains("closed")
        );
        // The decision about the component's checks is the one said already.
        assert_eq!(
            Open::new(1, vec![], vec![], vec![])
                .beside("heldBack", None, "A decision about ax's checks is open.")
                .words(),
            None
        );
        assert_eq!(
            Open::new(2, vec![], vec![], vec![])
                .beside("heldBack", None, "A decision about ax's checks is open.")
                .words()
                .unwrap(),
            "1 more decision waits for an answer"
        );
        // What a pass that read nothing finds listed is from an earlier one.
        assert_eq!(open().beside("failed", None, "").words(), None);
    }
}
