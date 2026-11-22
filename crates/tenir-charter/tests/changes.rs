// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

mod common;

use serde::Deserialize;
use tenir_charter::changes;
use tenir_record::Snapshot;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    base: String,
    #[serde(default)]
    remove: Vec<String>,
    expect: Vec<String>,
}

#[test]
fn fixture_pairs_give_the_expected_changes() {
    let pairs = common::pairs::<Case>("changes", |c| &c.base, |c| &c.remove);
    for pair in pairs {
        let (base, base_errors) = Snapshot::from_files(pair.base);
        let (head, head_errors) = Snapshot::from_files(pair.head);
        assert!(
            base_errors.is_empty(),
            "{}: base: {base_errors:#?}",
            pair.name
        );
        assert!(
            head_errors.is_empty(),
            "{}: head: {head_errors:#?}",
            pair.name
        );
        let mut got: Vec<String> = changes(&base, &head)
            .iter()
            .map(ToString::to_string)
            .collect();
        let mut expected = pair.case.expect.clone();
        got.sort();
        expected.sort();
        assert_eq!(got, expected, "{}", pair.name);
    }
}

#[test]
fn changes_come_in_a_stable_order() {
    let pairs = common::pairs::<Case>("changes", |c| &c.base, |c| &c.remove);
    let pair = pairs.iter().find(|p| p.name == "gate-and-outside").unwrap();
    let (base, _) = Snapshot::from_files(pair.base.clone());
    let (head, _) = Snapshot::from_files(pair.head.clone());
    assert_eq!(changes(&base, &head), changes(&base, &head));
    let reverse: Vec<String> = changes(&head, &base)
        .iter()
        .map(ToString::to_string)
        .collect();
    assert!(
        reverse.contains(&"outside docs/notes.md added".to_string()),
        "{reverse:?}"
    );
}
