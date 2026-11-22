# The record of cluster __CLUSTER__

Tenir builds, runs and keeps the AI platform of this cluster. This repository is its record: everything Tenir knows and everything it has done is here, and nothing else holds state.

| Path | What it holds | Written by |
| --- | --- | --- |
| `charter/__CLUSTER__.yaml` | What may run, each team's share, and what Tenir may do alone | Ops |
| `workloads/<team>/<name>/` | A workload and its scenarios | The AI crew, drafted by Tenir |
| `decisions/` | Questions for one crew, with their options | Tenir opens them, the owning crew answers |
| `changelog/__CLUSTER__/` | Every change Tenir made, with its evidence | Tenir |
| `platform/__CLUSTER__/` | What Tenir assembled, and how to rebuild it without Tenir | Tenir |

Every change is a pull request. The `tenir/verify` check, which only the `tenir-verify` app posts, passes it when the charter lets it merge as it is, and otherwise names who has to approve it. After an approval, run the `tenir-verify` workflow for the pull request, or wait for its next scheduled run. Nobody edits `platform/` by hand: pin a component in the charter instead.
