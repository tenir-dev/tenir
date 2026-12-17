# Record of the lab cluster, with an agent tried before it serves

This is the `agents-placed` record with release-helper placed for the first
time: its entry carries the mark `trying`, so that its trial runs before any
caller is let in. Its generated tree is what `tenir render` writes for it.

To write it again when a pack's pin moves, run `tenir render --repo <this directory> --cluster lab` on it: the command writes the generated tree under `platform/lab/` from `platform/lab/platform.yaml` and the charter, and nothing else of the record changes. The entry's `trying: true` in `platform/lab/platform.yaml` is the only line this tree adds to `agents-placed`; copy `agents-placed` over this tree first when that one moves, put the line back, and render.
