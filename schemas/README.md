# Schemas

JSON Schemas of every file in a Tenir record repository: the charter, workloads, scenarios, decisions, the changelog and the platform. They are generated from the Rust types in [`crates/tenir-record`](../crates/tenir-record/), together with [`docs/reference/record.md`](../docs/reference/record.md), and a test fails when they are out of date. Do not edit them by hand; regenerate them:

```bash
TENIR_UPDATE_SCHEMAS=1 cargo test -p tenir-record
```

Editors that understand JSON Schema can validate a record's files against them.
