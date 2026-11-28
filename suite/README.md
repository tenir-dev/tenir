# The end-to-end suite

The suite runs Tenir's keeper against a real kind cluster with Agent Substrate, AX and Argo CD, and drives it through pull requests on a local Git server, the way a team would. Each scenario starts from a record, lets the keeper work, and checks what the cluster and the record show at the end.

```bash
suite/run.sh first-task                 # one scenario, on a cluster it creates and removes
TENIR_SUITE_REUSE=1 suite/run.sh hold   # on a cluster that is already up
suite/run.sh                            # every scenario
```

Docker needs at least 8 GiB of memory. A full run takes about an hour and a half, because each scenario builds what it needs from scratch.

Beside other kind clusters on the same Docker, such as a lab in Rancher Desktop, set `KIND_EXPERIMENTAL_DOCKER_NETWORK=tenir-suite` for the whole run. The suite's cluster then has a Docker network of its own and a registry of its own on it, `tenir-suite-registry`, which pods reach as `kind-registry` and this machine at `localhost:5001`, through [`cluster/substrate-registry.patch`](cluster/substrate-registry.patch) to Agent Substrate's script. Without it, `cluster/up.sh` stops when the Docker's `kind-registry` is another cluster's, which that script would delete. Either way, it stops when `localhost:5001` on this machine is another Docker's, such as Docker Desktop's beside Rancher Desktop.

Two kind clusters on one Docker VM share its inotify instances. Raise them as [kind's known issues](https://kind.sigs.k8s.io/docs/user/known-issues/#pod-errors-due-to-too-many-open-files) say, `fs.inotify.max_user_instances=512` and `fs.inotify.max_user_watches=524288`; in Rancher Desktop, `rdctl shell sudo sysctl -w …` lasts until its VM restarts. At Rancher Desktop's 128, the second cluster's kube-proxy stops at "too many open files", and `cluster/up.sh` warns.

Two scenarios need the node's kernel to count memory pressure (PSI): `conflict-allocation`, and `engine-eval`, which replays it. Without it, Agent Substrate's worker cannot tell a run killed at its memory limit: AX says only that the sandbox exited, and the run's recorded peak is the worker's last usage sample, taken once a minute, so the keeper learns of the kill only when a sample lands in the seconds before it. Before either scenario the suite reads `/proc/pressure/memory` on each node, and where it is missing it prints `NOT RUN` with the reason and goes on with the rest. Rancher Desktop's VM kernel has the counters off; a kernel that has them built in turns them on with `psi=1` on its command line.

The suite exits with 0 when every scenario it ran passed and none was left out, 1 when one failed, and 3 when none failed but some were not run on this machine, which its last line names with the reason. A run that left scenarios out is no full pass, and no failure either. 2 means the suite could not start.

Three scenarios are left out of a full run, and run only when named. `slack-live` needs a person in a Slack channel, and the team's own Slack app's tokens. `console-live` needs a person at a browser on this machine, the team's own `tenir` GitHub App with the callback `http://127.0.0.1:8070/github/callback`, and a model key: its opening comment names its variables, and `TENIR_CONSOLE_LIVE_STANDINS=1` rehearses it with stand-ins instead. `console` drives Tenir's console from the Chrome of the machine that runs the suite, headless; `TENIR_SUITE_CHROME` names another Chrome binary. It keeps each page's text and a picture of it under `console/` in the suite's work directory. A release's acceptance run names it after the live tests, so the machine that runs `acceptance.sh` needs Chrome.

| Path | What it holds |
| --- | --- |
| [`src/scenarios/`](src/scenarios/) | One file per scenario, each opening with a comment that says what it proves. `mod.rs` lists them in the order a full run takes. |
| `src/browser.rs`, `src/standin_github.rs` | The console scenario's browser, driven through Chrome's DevTools protocol, and its stand-in of GitHub's sign-in. |
| [`cluster/`](cluster/) | Creating and removing the kind cluster, the local Git server, the image the cluster's Jobs run, and `load-images.sh`, which loads the pack images from the `pack-export` workflow's artifact on a machine that cannot read Tenir's registry. |
| [`packs/`](packs/) | Packs only the suite uses: one that fails on purpose, and the previous release's AX pack for the upgrade scenario. |
| `run.sh` | Brings the cluster up, builds Tenir and the suite with optimisations (the workspace's `suite` profile), runs the scenarios named, and takes the cluster down. |
| `acceptance.sh` | The acceptance run against a release's published artifacts rather than this checkout: the gate's proofs, every scenario of a full run, the live tests, and then the console scenario, so it needs Chrome. Any failed proof fails it, as does a scenario that failed or was not run, and its logs pass through the secret filter. Each line of a scenario's log starts with the time it was printed, and each result says how long its scenario took. `--only gate` runs the gate's proofs alone. |
| `live.sh` | The tests marked `#[ignore]` that need the suite's cluster. |
| `gate/run.sh` | The gate's cases as pull requests on a record repository on GitHub that has the gate set up, each judged by the gate's own workflow and app, then the ways around the gate. It needs no cluster: two people's tokens, the `tenir` app's key and a release's image, as its opening comment says. It is not part of `acceptance.sh`. |
| `gate/build.sh` | The keeper that ships, building through that gate: on a fresh kind cluster, what `tenir install` prints, unfiltered, with the keeper's own Deployment, until it has built the platform and keeps `echo`. The script takes people's steps alone: the charter's change, `echo`'s declaration and acceptance, and an approval as ops of each change to the platform that waits for one. It needs a release's binary and images, one person's token and the `tenir` app's key, as its opening comment says. It is not part of `acceptance.sh`. |
| `gate/timeline.sh` | A build's timeline, read from GitHub, the record's changelog and Argo CD: for each step, its pull request opened, the gate's check, the merge, Argo CD seeing the commit and syncing it, synced and healthy, the keeper's `applied` check and the next pull request; then the build's time split into those waits, and each run of the gate split into the runner starting, the image's pull and the check. It changes nothing. Without a cluster it gives GitHub's and the changelog's columns. Argo CD keeps neither when it saw a commit nor when it turned healthy, so `timeline.sh watch` prints that during a build, as its opening comment says. |
| `preflight/` | `tenir preflight` against a cluster through a read-only account. |
