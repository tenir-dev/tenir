// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The gate's runs, watched while a pull request waits for its verdict.
//!
//! The gate runs on the Git host's machines. When a run never started, broke
//! off, or was cancelled, no verdict comes, and nothing on the pull request
//! says so. The watch reads how the run of each waiting pull request stands,
//! says it in words for every place that shows the wait, and asks the gate
//! again by itself: rarely, since a run that ends early may be one whose
//! minutes ran out, and in one run for all where one thing stops them all.

use std::collections::BTreeMap;
use std::sync::Mutex;

use tenir_githost::gate_run::GateRun;
use tenir_githost::{ChangeStatus, Gate, GitHost, Revision};
use tenir_record::values::Timestamp;

/// Minutes before each request for one run for every open pull request,
/// when no run starts at all: the last one from then on. A job the host
/// gives no machine costs nothing, and the one that starts judges them all.
const FOR_ALL_AFTER: [i64; 4] = [5, 10, 20, 30];

/// Minutes before each request for another run for a pull request whose own
/// came to nothing: the last one from then on. Such a run did start, so each
/// costs workflow minutes. Where several are due, one run judges them all.
const FOR_ONE_AFTER: [i64; 6] = [10, 30, 60, 120, 240, 360];

/// When the gate is asked again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ask {
    /// How many times it was asked already.
    times: usize,
    last: Option<Timestamp>,
    next: Timestamp,
}

impl Ask {
    fn first(now: Timestamp, after: &[i64]) -> Self {
        Self {
            times: 0,
            last: None,
            next: in_minutes(now, after[0]),
        }
    }

    fn asked(&mut self, now: Timestamp, after: &[i64]) {
        self.times += 1;
        self.last = Some(now);
        self.next = in_minutes(now, after[self.times.min(after.len() - 1)]);
    }

    fn is_due(&self, now: Timestamp) -> bool {
        self.next <= now
    }
}

fn in_minutes(from: Timestamp, minutes: i64) -> Timestamp {
    from.as_jiff()
        .checked_add(jiff::SignedDuration::from_mins(minutes))
        .map_or(from, Timestamp::from_jiff)
}

#[derive(Debug, Default)]
struct Held {
    /// The next run for every open pull request, while none starts.
    for_all: Option<Ask>,
    /// The pull requests that came to nothing when that run was last asked
    /// for, at the heads they had.
    asked_for: BTreeMap<u64, Revision>,
    /// The next run for one pull request, at the head it is for.
    for_one: BTreeMap<u64, (Revision, Ask)>,
    /// Whether the workflow was off at the last look.
    off: bool,
    /// What to say of each pull request without a verdict coming, and the
    /// head it is said of.
    words: BTreeMap<u64, (Revision, String)>,
    /// Why the runs could not be read last, said once in the log.
    unread: Option<String>,
}

/// What the keeper knows of the gate's runs between its ticks.
#[derive(Debug, Default)]
pub struct GateWatch(Mutex<Held>);

/// Whether a pull request waits for a verdict: it has none, or the one it
/// has is from before an approval, so that the gate was asked again.
pub(crate) fn waits(change: &ChangeStatus) -> bool {
    match change.gate {
        Gate::Pending => true,
        Gate::Failed { .. } => !change.approvals.is_empty(),
        Gate::Passed => false,
    }
}

impl GateWatch {
    /// What to say of each pull request for which no verdict is coming, or
    /// whose run was asked for again: how its run stands, and what follows.
    /// The words follow "#12 waits, and " and have no full stop at the end.
    pub fn words(&self) -> BTreeMap<u64, String> {
        self.0
            .lock()
            .map(|held| {
                held.words
                    .iter()
                    .map(|(number, (_, words))| (*number, words.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The same for one pull request.
    pub fn of(&self, number: u64) -> Option<String> {
        let held = self.0.lock().ok()?;
        held.words.get(&number).map(|(_, words)| words.clone())
    }

    /// That a workload's proof waits in pull request `number`, and on what.
    pub fn proof_waits(&self, number: u64) -> String {
        match self.of(number) {
            Some(words) => format!("its proof waits in #{number}, and {words}"),
            None => format!("its proof waits in #{number} for the gate"),
        }
    }

    /// Looks at the runs of the open pull requests that wait for a verdict,
    /// and asks the gate again where one came to nothing and it is time.
    pub async fn look<H: GitHost + Sync>(&self, host: &H, open: &[ChangeStatus], now: Timestamp) {
        let waiting: Vec<&ChangeStatus> = open.iter().filter(|c| waits(c)).collect();
        let mut runs: Vec<(&ChangeStatus, GateRun)> = Vec::new();
        for change in &waiting {
            match host.gate_run(change).await {
                Ok(Some(run)) => runs.push((change, run)),
                Ok(None) => {}
                Err(e) => {
                    // What was read before is said until it can be read
                    // again, of what still waits as it did.
                    self.not_read(&e.to_string(), &waiting);
                    return;
                }
            }
        }
        let (for_all, for_one) = self.due(&waiting, &runs, now);
        if for_all || for_one.len() > 1 {
            let asked = host.run_gate_for_all().await;
            log_asked("every open pull request", asked);
        } else if let Some(number) = for_one.first()
            && let Some((change, _)) = runs.iter().find(|(c, _)| c.change.number == *number)
        {
            let asked = host.run_gate(&change.change).await;
            log_asked(&format!("#{number}"), asked);
        }
        self.say(&runs, now);
    }

    fn not_read(&self, why: &str, waiting: &[&ChangeStatus]) {
        let Ok(mut held) = self.0.lock() else {
            return;
        };
        held.words.retain(|number, (head, _)| {
            waiting
                .iter()
                .any(|c| c.change.number == *number && c.head == *head)
        });
        if held.unread.as_deref() != Some(why) {
            eprintln!("tenir keeper: how the gate's runs stand could not be read: {why}");
            held.unread = Some(why.to_owned());
        }
    }

    /// What is due now: a run for every open pull request, and the pull
    /// requests a run of their own is due for. Both are counted as asked for,
    /// also when the host then refuses: it is asked again at the next time.
    fn due(
        &self,
        waiting: &[&ChangeStatus],
        runs: &[(&ChangeStatus, GateRun)],
        now: Timestamp,
    ) -> (bool, Vec<u64>) {
        let Ok(mut held) = self.0.lock() else {
            return (false, Vec::new());
        };
        held.unread = None;
        held.for_one.retain(|n, (head, _)| {
            waiting
                .iter()
                .any(|c| c.change.number == *n && c.head == *head)
        });
        let off = runs.iter().any(|(_, run)| {
            matches!(
                run,
                GateRun::SwitchedOff { .. } | GateRun::NoWorkflow { .. }
            )
        });
        let on_again = held.off && !off && !waiting.is_empty();
        held.off = off;
        let none_starts = runs.iter().any(|(_, run)| run.is_everyone_s());
        let under_way = runs.iter().any(|(_, run)| run.is_under_way());
        let mut for_all = false;
        if none_starts || on_again {
            let ask = held
                .for_all
                .get_or_insert_with(|| Ask::first(now, &FOR_ALL_AFTER));
            // A run the host never made, and one it could not make while the
            // workflow was off, are asked for at once.
            let never_made =
                ask.times == 0 && runs.iter().any(|(_, run)| matches!(run, GateRun::NoRun));
            if ask.is_due(now) || on_again || never_made {
                ask.asked(now, &FOR_ALL_AFTER);
                for_all = true;
                held.asked_for = runs
                    .iter()
                    .filter(|(_, run)| !run.is_under_way())
                    .map(|(c, _)| (c.change.number, c.head.clone()))
                    .collect();
            }
        } else if !under_way && !off {
            held.for_all = None;
        }
        let mut for_one = Vec::new();
        if !for_all {
            for (change, run) in runs {
                if run.is_everyone_s() || !run.may_ask_again() {
                    continue;
                }
                let (_, ask) = held
                    .for_one
                    .entry(change.change.number)
                    .or_insert_with(|| (change.head.clone(), Ask::first(now, &FOR_ONE_AFTER)));
                if ask.is_due(now) {
                    ask.asked(now, &FOR_ONE_AFTER);
                    for_one.push(change.change.number);
                }
            }
        }
        (for_all, for_one)
    }

    fn say(&self, runs: &[(&ChangeStatus, GateRun)], now: Timestamp) {
        let Ok(mut held) = self.0.lock() else {
            return;
        };
        let words = runs
            .iter()
            .filter_map(|(change, run)| {
                let number = change.change.number;
                let own = held.for_one.get(&number).map(|(_, ask)| *ask);
                let ask = if run.is_everyone_s() {
                    held.for_all
                } else {
                    own
                };
                let with_all = (held.asked_for.get(&number) == Some(&change.head))
                    .then_some(held.for_all)
                    .flatten();
                let said = said(run, ask, own.or(with_all), now)?;
                let words = tenir_secrets::filter(&said).text;
                Some((number, (change.head.clone(), words)))
            })
            .collect();
        held.words = words;
    }
}

/// The words for one run. `ask` is when the gate is asked again for a run
/// like it, and `asked` when it last was for this pull request.
fn said(run: &GateRun, ask: Option<Ask>, asked: Option<Ask>, now: Timestamp) -> Option<String> {
    if run.is_worth_a_word(now) {
        let next = run.next(ask.map(|ask| ask.next));
        return Some(if next.is_empty() {
            run.words()
        } else {
            format!("{}. {next}", run.words())
        });
    }
    let last = asked?.last?;
    Some(format!(
        "{}{}: {}",
        tenir_chat::words::ASKED_AGAIN,
        last.as_jiff().strftime("%H:%M UTC"),
        run.words()
    ))
}

fn log_asked(what: &str, asked: Result<(), tenir_githost::Error>) {
    match asked {
        Ok(()) => eprintln!(
            "tenir keeper: the gate's run came to nothing, so the gate is asked to judge {what} again"
        ),
        Err(e) => eprintln!("tenir keeper: asking the gate to judge {what} again: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tenir_githost::{ChangeRef, Error, State};

    /// A host that says how the gate's run stands, and keeps what it was
    /// asked.
    #[derive(Default)]
    struct Host {
        run: Mutex<Option<GateRun>>,
        unread: Mutex<bool>,
        for_all: Mutex<usize>,
        for_one: Mutex<Vec<u64>>,
    }

    macro_rules! never {
        ($($name:ident($($arg:ty),*) -> $out:ty;)*) => {
            $(async fn $name(&self, $(_: $arg),*) -> Result<$out, Error> {
                unreachable!("the watch does not ask this")
            })*
        };
    }

    impl GitHost for Host {
        never! {
            head() -> Revision;
            open_change(tenir_githost::NewChange) -> ChangeRef;
            push_to_change(&ChangeRef, tenir_githost::Files) -> ();
            rebuild_change(&ChangeRef, &Revision, tenir_githost::NewChange) -> ();
            behind(&Revision) -> bool;
            made_on_main(&ChangeStatus) -> Option<bool>;
            change(&ChangeRef) -> ChangeStatus;
            find_change(&str) -> Option<ChangeStatus>;
            has_branch(&str) -> bool;
            delete_branch(&str) -> ();
            open_changes(&tenir_record::RecordPath) -> Vec<ChangeStatus>;
            all_open_changes() -> Vec<ChangeStatus>;
            comments(&ChangeRef) -> Vec<tenir_githost::Comment>;
            merge(&ChangeRef) -> Revision;
            close_change(&ChangeRef) -> ();
            comment(&ChangeRef, &str) -> ();
        }
        async fn run_gate(&self, change: &ChangeRef) -> Result<(), Error> {
            self.for_one.lock().unwrap().push(change.number);
            Ok(())
        }
        async fn run_gate_for_all(&self) -> Result<(), Error> {
            *self.for_all.lock().unwrap() += 1;
            Ok(())
        }
        async fn gate_run(&self, _: &ChangeStatus) -> Result<Option<GateRun>, Error> {
            if *self.unread.lock().unwrap() {
                return Err(Error::Host("no route to host".into()));
            }
            Ok(self.run.lock().unwrap().clone())
        }
    }

    fn change(number: u64, gate: Gate, approvals: &[&str]) -> ChangeStatus {
        ChangeStatus {
            change: ChangeRef {
                number,
                branch: format!("tenir/{number}"),
            },
            title: "Prove growth/echo".into(),
            author: "tenir[bot]".into(),
            state: State::Open,
            head: Revision("abc".into()),
            base: Revision::default(),
            gate,
            approvals: approvals.iter().map(|a| (*a).to_owned()).collect(),
            paths: Vec::new(),
            moved_from: Vec::new(),
            merged_at: None,
            closed_at: None,
        }
    }

    fn minute(minutes: i64) -> Timestamp {
        in_minutes(Timestamp::parse("2026-12-19T21:00:00Z").unwrap(), minutes)
    }

    fn never_started() -> GateRun {
        GateRun::NeverStarted {
            why: Some("The spending limit is reached".into()),
            url: "https://github.com/acme/record/actions/runs/1".into(),
        }
    }

    struct Evening {
        host: Host,
        watch: GateWatch,
        open: Vec<ChangeStatus>,
    }

    impl Evening {
        fn with(open: Vec<ChangeStatus>) -> Self {
            Self {
                host: Host::default(),
                watch: GateWatch::default(),
                open,
            }
        }

        async fn at(&self, minutes: i64, run: Option<GateRun>) -> Option<String> {
            *self.host.run.lock().unwrap() = run;
            self.watch
                .look(&self.host, &self.open, minute(minutes))
                .await;
            self.watch.of(self.open[0].change.number)
        }

        fn asked(&self) -> (usize, usize) {
            (
                *self.host.for_all.lock().unwrap(),
                self.host.for_one.lock().unwrap().len(),
            )
        }
    }

    /// The minutes are gone for two hours: the gate is asked a handful of
    /// times, for every pull request at once, and goes on by itself.
    #[tokio::test]
    async fn while_no_run_starts_the_gate_is_asked_rarely_and_for_all_at_once() {
        let evening = Evening::with(vec![
            change(197, Gate::Pending, &[]),
            change(199, Gate::Pending, &[]),
        ]);
        assert_eq!(
            evening.at(0, Some(never_started())).await.as_deref(),
            Some(
                "the gate's run never started. GitHub says: \"The spending limit is reached\". That is to be put right on GitHub, not in Tenir. Tenir asks for another run by itself, next at 21:05 UTC"
            )
        );
        assert_eq!(evening.asked(), (0, 0));
        for minutes in 1..=120 {
            evening.at(minutes, Some(never_started())).await;
        }
        // At 5, 15, 35, 65 and 95 minutes.
        assert_eq!(evening.asked(), (5, 0));
        assert!(
            evening
                .watch
                .of(199)
                .is_some_and(|words| words.ends_with("next at 23:05 UTC"))
        );
        // The run asked for at 23:05 starts.
        evening.at(125, Some(never_started())).await;
        assert_eq!(
            evening
                .at(
                    126,
                    Some(GateRun::Running {
                        since: Some(minute(125))
                    })
                )
                .await
                .as_deref(),
            Some(
                "its run before gave no verdict, so Tenir asked for another at 23:05 UTC: the gate is judging it now, since 23:05 UTC"
            )
        );
        let judged = Evening {
            open: vec![change(197, Gate::Passed, &[])],
            ..evening
        };
        assert_eq!(judged.at(127, None).await, None);
        assert_eq!(judged.asked(), (6, 0));
        // The next time it starts from the beginning.
        let again = Evening {
            open: vec![change(200, Gate::Pending, &[])],
            ..judged
        };
        assert!(
            again
                .at(200, Some(never_started()))
                .await
                .is_some_and(|words| words.ends_with("next at 00:25 UTC"))
        );
    }

    #[tokio::test]
    async fn a_run_that_broke_off_is_asked_for_again_on_its_own() {
        let evening = Evening::with(vec![change(12, Gate::Pending, &[])]);
        let broke = || {
            Some(GateRun::Broke {
                step: Some("The Tenir image".into()),
                why: None,
                out_of_time: false,
                url: "https://github.com/acme/record/actions/runs/2".into(),
            })
        };
        for minutes in 0..=24 * 60 {
            evening.at(minutes, broke()).await;
        }
        // At 10, 40, 100, 220, 460, 820 and 1180 minutes.
        assert_eq!(evening.asked(), (0, 7));
        // A new head is a new start.
        let mut open = evening.open.clone();
        open[0].head = Revision("def".into());
        let pushed = Evening { open, ..evening };
        assert!(
            pushed
                .at(0, broke())
                .await
                .is_some_and(|words| words.ends_with("next at 21:10 UTC"))
        );
    }

    /// Several whose runs broke off cost one run together, not one each. One
    /// that came later was not asked for, and does not read as if it was.
    #[tokio::test]
    async fn several_that_broke_off_are_asked_for_in_one_run() {
        let evening = Evening::with(vec![
            change(12, Gate::Pending, &[]),
            change(13, Gate::Pending, &[]),
        ]);
        let cancelled = || {
            Some(GateRun::Cancelled {
                url: "https://github.com/acme/record/actions/runs/2".into(),
            })
        };
        for minutes in 0..=10 {
            evening.at(minutes, cancelled()).await;
        }
        assert_eq!(evening.asked(), (1, 0));
        let mut open = evening.open.clone();
        open.push(change(14, Gate::Pending, &[]));
        let later = Evening { open, ..evening };
        let going = later.at(11, Some(GateRun::Running { since: None })).await;
        assert_eq!(
            going.as_deref(),
            Some(
                "its run before gave no verdict, so Tenir asked for another at 21:10 UTC: the gate is judging it now"
            )
        );
        assert_eq!(later.watch.of(14), None);
    }

    #[tokio::test]
    async fn a_workflow_that_is_off_is_asked_nothing_until_it_is_on_again() {
        let evening = Evening::with(vec![change(12, Gate::Pending, &[])]);
        let off = || {
            Some(GateRun::SwitchedOff {
                by_the_host: false,
                turn_on: "gh workflow enable tenir-verify.yml --repo acme/record".into(),
            })
        };
        for minutes in 0..=300 {
            evening.at(minutes, off()).await;
        }
        assert_eq!(evening.asked(), (0, 0));
        assert_eq!(
            evening.at(301, off()).await.as_deref(),
            Some(
                "the gate's workflow is switched off on GitHub, so no run starts. To switch it on: gh workflow enable tenir-verify.yml --repo acme/record. Tenir then asks for a run by itself"
            )
        );
        evening.at(302, None).await;
        assert_eq!(evening.asked(), (1, 0));
    }

    /// Runs that wait, or run, are asked for nothing; a run that the host
    /// never made is asked for at once, and then as rarely as the others.
    #[tokio::test]
    async fn what_is_on_its_way_is_left_alone() {
        let evening = Evening::with(vec![change(12, Gate::Pending, &[])]);
        let queued = || {
            Some(GateRun::Queued {
                since: Some(minute(0)),
            })
        };
        assert_eq!(evening.at(1, queued()).await, None);
        assert!(
            evening
                .at(30, queued())
                .await
                .is_some_and(|words| words.contains("still queued on GitHub, since 21:00 UTC"))
        );
        assert_eq!(evening.asked(), (0, 0));
        evening.at(31, Some(GateRun::NoRun)).await;
        evening.at(32, Some(GateRun::NoRun)).await;
        assert_eq!(evening.asked(), (1, 0));
    }

    /// A verdict from before an approval is waited on too; one that nobody
    /// approved is an answer. What cannot be read leaves what was said.
    #[tokio::test]
    async fn an_approved_change_waits_for_the_verdict_that_counts() {
        let refused = || Gate::Failed {
            summary: "approval from ops (avery)".into(),
        };
        let unapproved = Evening::with(vec![change(12, refused(), &[])]);
        assert_eq!(unapproved.at(0, Some(never_started())).await, None);
        let approved = Evening::with(vec![change(12, refused(), &["avery"])]);
        let words = approved.at(0, Some(never_started())).await;
        assert!(words.is_some());
        *approved.host.unread.lock().unwrap() = true;
        assert_eq!(approved.at(1, None).await, words);
        // Judged, or pushed to, meanwhile: what was said is over.
        let passed = Evening {
            open: vec![
                change(12, Gate::Passed, &[]),
                change(13, Gate::Pending, &[]),
            ],
            ..approved
        };
        assert_eq!(passed.at(2, None).await, None);
        let approved = Evening::with(vec![change(12, refused(), &["avery"])]);
        let words = approved.at(0, Some(never_started())).await;
        assert_eq!(
            approved.watch.proof_waits(12),
            format!("its proof waits in #12, and {}", words.unwrap())
        );
        assert_eq!(
            approved.watch.proof_waits(13),
            "its proof waits in #13 for the gate"
        );
    }
}
