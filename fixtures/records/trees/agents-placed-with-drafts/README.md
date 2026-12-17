# Record of the lab cluster, with a placed agent and two drafts

This is the `agents-placed` record, with two agents that are only declared:
growth's digest-bot and claims' triage-bot. Neither is accepted, so neither
is placed. The gate's cases for a trial, the run Tenir makes of a declared
agent before it is proposed, start from here: a trial runs only for a team
whose objects are on the platform already, and growth's release-helper is
placed.

The platform file and everything under platform/lab/ are those of
`agents-placed`: a draft brings nothing to render.

To write it again when a pack's pin moves, run `tenir render --repo <this directory> --cluster lab` on it: the command writes the generated tree under `platform/lab/` from `platform/lab/platform.yaml` and the charter, and nothing else of the record changes. `agents-placed` is written by the test named in its README; copy its files over this tree first when that one moves, and keep the two drafts under `workloads/`.
