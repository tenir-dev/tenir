# Change fixtures

Each directory is one pair of snapshots. The base is a tree under
`fixtures/records/trees/`. The head is that tree, minus the files that
`case.yaml` lists under `remove`, with the files under `head/` added or
replacing their namesakes. `expect` lists the changes the pair must give,
as `tenir_charter::Change` prints them, in any order.
