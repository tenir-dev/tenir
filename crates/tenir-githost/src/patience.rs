// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! How long a step that only waits bears a GitHub that does not answer.
//!
//! A wait reads GitHub again and again, so a read that got no answer is a
//! read to make again: the network of whoever waits drops for a minute, and
//! comes back. It says so in one line, once the drop is no blink, and gives
//! up in the end.

use std::time::Duration;

use tokio::time::Instant;

/// How long a wait goes on without any answer.
pub const NO_ANSWER_FOR: Duration = Duration::from_secs(10 * 60);

/// How long an outage lasts before it is worth a line.
const WORTH_A_LINE: Duration = Duration::from_secs(5);

/// How long before each read is made again, the last one from then on.
const AGAIN_AFTER: [Duration; 6] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(20),
    Duration::from_secs(30),
];

/// An outage of the host, as a wait sees it: from the first read that got no
/// answer to the next one that did.
#[derive(Debug, Default)]
pub struct Outage {
    since: Option<Instant>,
    missed: usize,
    told: bool,
}

/// What a wait does about a read that got no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Missed {
    /// Read again after this long, having said the line, when there is one.
    Again {
        after: Duration,
        line: Option<String>,
    },
    /// It has gone on for too long.
    GiveUp(String),
}

impl Outage {
    /// The host answered: whatever outage there was is over.
    pub fn answered(&mut self) {
        *self = Self::default();
    }

    /// A read got no answer, since `why`. `began` is when that read was
    /// made: the outage counts from there.
    pub fn missed(&mut self, began: Instant, why: &str) -> Missed {
        let since = *self.since.get_or_insert(began);
        let lasted = since.elapsed();
        if lasted >= NO_ANSWER_FOR {
            return Missed::GiveUp(format!(
                "GitHub could not be read for {} minutes: {why}",
                NO_ANSWER_FOR.as_secs() / 60
            ));
        }
        let after = AGAIN_AFTER[self.missed.min(AGAIN_AFTER.len() - 1)];
        self.missed += 1;
        let line = (!self.told && lasted + after >= WORTH_A_LINE).then(|| {
            self.told = true;
            format!(
                "GitHub cannot be read right now ({why}). Nothing is lost: this goes on once it can be, and gives up after {} minutes at most.",
                NO_ANSWER_FOR.as_secs() / 60
            )
        });
        Missed::Again { after, line }
    }
}

/// Why a request got no answer, in the plainest words its error holds: the
/// innermost cause, such as "operation timed out", and not the layers of the
/// client around it.
pub fn why_unanswered(error: &(dyn std::error::Error + 'static)) -> String {
    let mut innermost = error;
    while let Some(source) = innermost.source() {
        innermost = source;
    }
    innermost.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How long a wait went on, and what it said, while every read failed at
    /// once for `down`.
    async fn drop_of(down: Duration) -> (Duration, Vec<String>, Option<String>) {
        let began = Instant::now();
        let mut outage = Outage::default();
        let mut said = Vec::new();
        while began.elapsed() < down {
            match outage.missed(Instant::now(), "no route to host") {
                Missed::Again { after, line } => {
                    said.extend(line);
                    tokio::time::sleep(after).await;
                }
                Missed::GiveUp(why) => return (began.elapsed(), said, Some(why)),
            }
        }
        outage.answered();
        (began.elapsed(), said, None)
    }

    #[tokio::test(start_paused = true)]
    async fn a_minute_without_a_network_is_one_line_and_the_wait_goes_on() {
        let (_, said, ended) = drop_of(Duration::from_secs(60)).await;
        assert_eq!(ended, None);
        assert_eq!(
            said,
            [
                "GitHub cannot be read right now (no route to host). Nothing is lost: this goes on once it can be, and gives up after 10 minutes at most."
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_blink_is_not_said_and_an_hour_is_given_up_after_ten_minutes() {
        let (_, said, ended) = drop_of(Duration::from_secs(2)).await;
        assert_eq!((said, ended), (Vec::new(), None));
        let (lasted, said, ended) = drop_of(Duration::from_secs(3600)).await;
        assert!(
            lasted >= NO_ANSWER_FOR && lasted < NO_ANSWER_FOR + Duration::from_secs(31),
            "{lasted:?}"
        );
        assert_eq!(said.len(), 1);
        assert_eq!(
            ended.as_deref(),
            Some("GitHub could not be read for 10 minutes: no route to host")
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_ends_an_outage_and_the_next_one_is_said_again() {
        let mut outage = Outage::default();
        let line = |missed| match missed {
            Missed::Again { line, .. } => line,
            Missed::GiveUp(why) => panic!("{why}"),
        };
        for _ in 0..2 {
            let began = Instant::now();
            tokio::time::sleep(Duration::from_secs(10)).await;
            assert!(line(outage.missed(began, "timed out")).is_some());
            assert!(line(outage.missed(Instant::now(), "timed out")).is_none());
            outage.answered();
        }
    }
}
