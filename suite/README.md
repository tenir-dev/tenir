# The end-to-end suite

The suite runs Tenir's keeper against a real kind cluster with Agent Substrate, AX and Argo CD, and drives it through pull requests on a local Git server, the way a team would. Each scenario starts from a record, lets the keeper work, and checks what the cluster and the record show at the end.

```bash
suite/run.sh first-task                 # one scenario, on a cluster it creates and removes
TENIR_SUITE_REUSE=1 suite/run.sh hold   # on a cluster that is already up
suite/run.sh                            # every scenario
```

Docker needs at least 8 GiB of memory. A full run takes a few hours, because each scenario builds what it needs from scratch.

| Path | What it holds |
| --- | --- |
| [`src/scenarios/`](src/scenarios/) | One file per scenario, each opening with a comment that says what it proves. `mod.rs` lists them in the order a full run takes. |
| [`cluster/`](cluster/) | Creating and removing the kind cluster, the local Git server, the image the cluster's Jobs run, and `load-images.sh`, which loads the pack images from the `pack-export` workflow's artifact on a machine that cannot read Tenir's registry. |
| [`packs/`](packs/) | Packs only the suite uses: one that fails on purpose, and the previous release's AX pack for the upgrade scenario. |
| `run.sh` | Brings the cluster up, builds Tenir, runs the scenarios named, and takes the cluster down. |
| `acceptance.sh` | The acceptance run against a release's published artifacts rather than this checkout. Any failed proof fails it, and its logs pass through the secret filter. `--only gate` runs the gate's proofs alone. |
| `live.sh` | The tests marked `#[ignore]` that need the suite's cluster. |
| `preflight/` | `tenir preflight` against a cluster through a read-only account. |
