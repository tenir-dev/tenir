// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The clock the tests read when `suite/clock.sh` moves it. A run of the
//! tests a year ahead proves something only if the tests saw that year.

use tenir_record::values::Timestamp;

#[test]
#[ignore = "suite/clock.sh runs it, with the clock it moved"]
fn the_tests_read_the_moved_clock() {
    let text = std::env::var("TENIR_TEST_CLOCK_FROM")
        .expect("TENIR_TEST_CLOCK_FROM names the moment suite/clock.sh moved the clock to");
    let from = Timestamp::parse(&text).unwrap().as_jiff().as_second();
    let now = Timestamp::now();
    assert!(
        (from..from + 86_400).contains(&now.as_jiff().as_second()),
        "the clock reads {now}, not a moment in the day from {text}"
    );
}
