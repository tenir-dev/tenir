## What changes

<!-- One or two sentences. The title follows Conventional Commits: type(scope): what changes. -->

## Why

<!-- The problem this solves. Link the issue: Fixes #123. -->

## How it is proven

<!-- The tests you added or changed, and for a pack or keeper change, the suite scenarios you ran with the end of their output. -->

## Checklist

- [ ] The four checks pass: `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo deny check`.
- [ ] New behaviour has a test; a fix has a test that failed before it.
- [ ] Changed snapshots were reviewed line by line.
- [ ] The documentation says what the change does, if a user can see it.
- [ ] Every commit is signed off (`git commit -s`).
- [ ] If a coding tool helped write this change, it is named here.
