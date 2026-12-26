# Testing

Tenir has three layers of tests: unit and integration tests that need nothing but Rust, tests marked `#[ignore]` that need a cluster or a live service, and the end-to-end suite that runs the keeper against a real kind cluster.

## Unit and integration tests

```bash
cargo test --workspace                  # everything that needs no cluster
cargo test -p tenir-charter             # one crate
cargo test -p tenir-keeper --test plan  # one test file
```

These run on every pull request. They use:

- **Snapshots** ([insta](https://insta.rs/)) for anything a person reads or a cluster applies: rendered manifests, CLI output, cards, pull request bodies. Review a changed snapshot with `cargo insta review`, line by line, and commit the new `.snap` file. Never commit a `.snap.new`.
- **Fixtures** under [`fixtures/`](../../fixtures/), with invented identities that [its README](../../fixtures/README.md) lists.
- **A local Git host** (`tenir_githost::LocalHost`) and mock HTTP servers ([wiremock](https://docs.rs/wiremock)) in place of GitHub, registries and the model.
- **A fixed clock.** No result may depend on the day a test runs. A scheduled CI job runs the whole workspace with its clock a year ahead to catch a test that does; `suite/clock.sh` runs it locally.
- **No sign-in of yours.** No result may depend on your registry sign-ins either. A test whose `tenir` may read a registry gives it an empty `DOCKER_CONFIG` of the test's own, or clears its environment, and a test that reads a registry itself passes its credentials. So no test asks Docker's credential helper, which on a Mac can ask for the keychain.

### Generated files

The record's JSON schemas under `schemas/` and [`docs/reference/record.md`](../reference/record.md) are generated from the Rust types. A test fails when they are out of date. After changing a record type:

```bash
TENIR_UPDATE_SCHEMAS=1 cargo test -p tenir-record
```

The crate diagram in the [building block view](../architecture/05-building-block-view.md#level-2-the-crates), and the list of dependencies under it, are generated from the workspace's manifests. A test fails when they are out of date; it reads the manifests as files and runs no cargo. After adding a crate, or changing what one depends on:

```bash
TENIR_UPDATE_CRATES=1 cargo test -p tenir --test crates
```

### The gate's cases

Each folder under [`fixtures/gate/`](../../fixtures/gate/) is one pull request with the verdict `tenir verify` must reach. A change to what the gate allows comes with a case that shows it, and usually one that shows what it still refuses.

`suite/gate/run.sh` opens the same cases as pull requests on a record repository on GitHub, where the ruleset and the `tenir-verify` app hold the gate, and compares each `tenir/verify` check with the case's verdict. Then it tries the ways around the gate: a forged check, a pull request judged against a side branch, a merge before the check, and pushes to the default branch. Its opening comment names what it needs; [Setting up the gate](../guides/gate-setup.md) sets up such a repository.

`suite/gate/build.sh` runs the keeper that ships against such a repository. On a fresh kind cluster it applies what `tenir install` prints, unfiltered, and takes only people's steps: the charter's change, the declaration of `echo` and its acceptance, and an approval as ops of each change to the platform that waits for one. It stops once `tenir status` says that `echo` is kept. Its opening comment names what it needs.

## Tests that need a cluster

Tests marked `#[ignore]` need the suite's cluster or a live service; each says what in its `ignore` reason. `suite/live.sh` runs those that need the suite's cluster.

## The end-to-end suite

```bash
suite/run.sh first-task                 # one scenario
TENIR_SUITE_REUSE=1 suite/run.sh hold   # on a cluster that is already up
TENIR_SUITE_KEEP=1 suite/run.sh         # every scenario, keeping the cluster afterwards
```

The suite creates a kind cluster with Agent Substrate's own setup at the version the Agent Substrate pack pins, runs a Git server in it for Argo CD to read, builds Tenir's image from the checkout and pushes it to the kind registry. Each scenario then starts from a record, drives the keeper tick by tick, approves what the charter says a person must approve, and checks the cluster and the record at the end.

With `TENIR_SUITE_ISSUER` set to an `https` address that the cluster's pods reach and that serves the discovery document, such as `https://kubernetes.default.svc`, the suite makes its kind cluster with an API server that names that issuer for service account tokens, as a managed cluster's API server names its own; unset, it keeps Kubernetes' own. The `suite` workflow's input `issuer` sets it. [The suite's README](../../suite/README.md) says the rest.

Requirements: Docker with at least 6 CPUs and 8 GiB of memory, kind and kubectl. A full run takes about an hour and a half. The `suite` workflow runs chosen scenarios on GitHub's runners on demand, in jobs of their own: the scenarios that need one node in one job, on a cluster of one node, or of two when its input `nodes` is 2 and the run names its scenarios; and each scenario that builds a platform with an agent in a job of its own on two nodes, with the one that goes on from its platform: `agent-remove-tenir` after `agent-first`, `agent-fault-worker` after `agent-tried-once` and `agent-sessions` after `agent-calls-agent`. A run that names no scenario on one node leaves the ten agent scenarios out, as the [suite's README](../../suite/README.md) says.

A runner has 4 CPUs, and a node offers what its machine has. A whole platform with its pool of workers asks for about 6 CPUs, so a scenario that builds one, as `build-from-empty`, `first-task` and `rebuild-from-record` do, needs `nodes=2` there: on one node the workers find no room, and the keeper undoes the build. Every node offers the machine's CPUs again, so two of them have room for it.

A run that names no scenario on one node is no full run. The run that tries everything, on a release candidate, is its acceptance: every scenario, with the clusters each needs, the live tests and the console scenario, each group of them on a machine of its own, and one table at the end. [Releasing](releasing.md) says how to run it and read it, and [`suite/acceptance/groups.yaml`](../../suite/acceptance/groups.yaml) which machine runs what.

`conflict-allocation` and `engine-allocation` also need the node's kernel to count memory pressure (PSI), so that a run killed for memory is known as such. Where the kernel does not, the suite reports the two as not run, with the reason, runs the rest, and exits with 3 rather than 0; the [suite's README](../../suite/README.md) says why and what the statuses mean.

Each scenario's file in [`suite/src/scenarios/`](../../suite/src/scenarios/) opens with what it proves. A scenario that drives the keeper also checks which changes waited for a person's approval, against what the charter says should.

## The install line

The `install` workflow tests [`scripts/install.sh`](../../scripts/install.sh), which `curl -fsSL https://dl.tenir.dev/install.sh | bash` runs, and [`scripts/publish-downloads.sh`](../../scripts/publish-downloads.sh), which copies a release to `dl.tenir.dev`. It runs only when one of them, `scripts/install-test/` or the workflow changes, since its macOS runner costs ten times the minutes. It lays out the two newest releases as `dl.tenir.dev` holds them, serves them from the runner, and runs the line in containers for Linux on amd64 and arm64 and on a Mac. Each run checks that `tenir --version` prints the release it asked for, that an archive with one byte changed is refused and nothing is installed, and that a machine it does not support is told so in one line. Then it copies the releases to an S3 server in a container and installs from there.

The same on your machine, with Docker for the S3 server:

```bash
for v in 0.6.2 0.6.1; do gh release download "v$v" --repo tenir-dev/tenir --dir "/tmp/rel/$v" --pattern 'tenir-*' --pattern SHA256SUMS; done
scripts/install-test/tree.sh /tmp/served /tmp/rel/0.6.2 /tmp/rel/0.6.1
python3 -m http.server 8000 --bind 127.0.0.1 --directory /tmp/served &
TENIR_INSTALL_DIR=/tmp/tenir-bin scripts/install-test/check.sh http://127.0.0.1:8000 0.6.2 0.6.1
docker run -d --rm --name tenir-s3 -p 127.0.0.1:9000:9000 -e RUSTFS_ACCESS_KEY=tenir-test -e RUSTFS_SECRET_KEY=tenir-test-only rustfs/rustfs:1.0.7
AWS_ENDPOINT_URL=http://127.0.0.1:9000 AWS_ACCESS_KEY_ID=tenir-test AWS_SECRET_ACCESS_KEY=tenir-test-only \
  scripts/install-test/publish-check.sh /tmp/rel/0.6.2 /tmp/rel/0.6.1
```

## The onboarding test

`suite/onboard.sh` does what a new person does, with nobody at the keyboard, on a cluster, a registry and a bucket the person brings. On this machine, made fresh for the run, the install line installs a release, then `tenir onboard --yes --approve build,placement`, given the cluster, the registry and the bucket, runs until Tenir keeps the sample task. Fresh means that the run has its own install folder and Tenir's folder, and a PATH that holds `gh` and the system's own folders alone. So `tenir onboard` finds none of this machine's Docker, kind, kubectl, crane or Go. A run on a cluster, a registry and a bucket given needs no Docker; `--stand-ins` and `--stand-in-cluster` do. Nothing reads a credential store: `DOCKER_CONFIG` is an empty folder of the run's own, and every credential is a file that `tenir onboard` reads. `gh` is signed in as it is on the machine.

The cluster, the registry and the bucket are files and names, which the run passes on to `tenir onboard`. The bucket is an S3 bucket: the run makes the Secret `tenir-snapshot-keys` in `ate-system` from its keys file with `kubectl`, as a person does, then gives `tenir onboard` Agent Substrate's settings for it and that Secret's name:

```bash
TENIR_ONBOARD_SEED=~/onboard-seed suite/onboard.sh --reset <owner>/<name> \
  --kubeconfig ~/cluster.kubeconfig --context <context> \
  --registry <registry>/<path> --registry-auth ~/registry-auth.json \
  --snapshot-endpoint <url> --snapshot-bucket <bucket> --snapshot-region <region> --snapshot-keys ~/snapshot-keys
```

`--registry-auth` is a Docker config with `auths` for pushing, or a token file, and `--registry-read-auth` may add read-only credentials, which the keeper reads the registry with. The test does with them what the person does: it copies the release into the registry with `tenir copy-images`, makes the Secrets `tenir-registry-push` and `tenir-registry-read` in `tenir-system` with `kubectl`, and gives `tenir onboard` the registry as its mirror and the Secrets by their names; `tenir onboard` reads neither file. A Docker config that names a `credsStore` or `credHelpers` is refused. With `--stand-ins` in their place, the test makes them itself in Docker with `suite/onboard/stand-ins.sh`, and takes them down after the run: the kind cluster `tenir-any-test`, the registry `tenir-any-registry`, which anyone may pull from and which takes a push only with the credentials the test writes, and the S3 store `tenir-any-s3` with a bucket and its keys file. `--until <step>` ends a run after that step, gives no approval, and passes once the step is done. `TENIR_ONBOARD_IMAGES` names OCI layouts of Tenir's images, as `gh run download` leaves the release workflow's artifact `image` or `pack-export.yml`'s: the run gives them to `tenir copy-images` as `--from-layouts`, so that no sign-in to ghcr.io is needed.

The two GitHub apps and the record repository are made once, beforehand, in a seed. The seed is Tenir's folder, a `TENIR_HOME`, as `tenir onboard --stop-after gate` and then `tenir onboard down --yes` leave it. That folder holds the apps' keys and a sign-in, so it stays readable by you alone. `suite/onboard.sh seed` makes one: it runs those two commands, and `tenir onboard` asks before its first change on each side and opens GitHub's four pages for you to click.

```bash
TENIR_ONBOARD_SEED=~/onboard-seed TENIR_ONBOARD_RECORD=<owner>/<name> suite/onboard.sh seed WHERE
```

A run reads the cluster's name, the record and the record's first commit from the seed's state. Its own Tenir folder holds a copy of that state, in which every step after the gate is to be done again, without the context, the registry or the runner the seed's onboarding chose, and a link to the seed's sign-in. The keys stay in the seed's folder. A run resets the record, and only when `--reset` names it: it says what it is about to do, then lifts the ruleset `tenir-gate`, moves `main` back to the record's first commit, and turns the ruleset on again, as the gate's proof does with its cases. It turns the ruleset on again on every way out, and says where to do it when it could not. It closes, renames and deletes nothing, since the keeper never opens again a pull request that a person closed.

```bash
TENIR_ONBOARD_SEED=~/onboard-seed suite/onboard.sh --reset <owner>/<name> WHERE              # the newest release, from dl.tenir.dev
TENIR_ONBOARD_VERSION=0.7.0 TENIR_ONBOARD_SEED=~/onboard-seed suite/onboard.sh --reset <owner>/<name> WHERE
TENIR_ONBOARD_RELEASE_DIR=dist TENIR_ONBOARD_SEED=~/onboard-seed suite/onboard.sh --reset <owner>/<name> --stand-ins --until install
```

The last one installs the archives and `SHA256SUMS` in `dist`, served on 127.0.0.1. A build of your own goes in such a folder under the version it prints, such as:

```bash
mkdir -p dist && tar -C target/release -czf dist/tenir-0.6.2-darwin-arm64.tar.gz tenir
(cd dist && shasum -a 256 tenir-0.6.2-darwin-arm64.tar.gz > SHA256SUMS)
```

A run takes over an hour. It shows what `tenir onboard` prints, then a summary:

- the commands typed;
- how long Tenir took to open its first pull request, and to keep the task;
- what the fresh PATH held besides `gh`.

Its logs pass through the secret filter. It exits with 0 once the task is kept, with 1 when it is not, and with 2 when it could not start, before it changed anything.

A run renews the seed's sign-in once that sign-in is eight hours old. GitHub takes each refresh token once, so the seed keeps the new one. A registry keeps the images that a run copied, so a second run to the same one takes less time than a first. A release's acceptance runs this test as its check `onboarding`, and with the sample images its agent part as `onboarding-agent`; [Releasing](releasing.md#what-the-keys-part-needs) says what they need.

### The agent part

With `--agent <dir>`, a run goes on once the sample task is kept, before it takes anything down, to an agent kept and called. It does what [your first agent](../guides/first-agent.md) has a team and its ops do, as the person that `tenir onboard` put in the charter's ops and in the team, which must be `gh`'s account. `<dir>` holds the sample images as OCI layouts, from the workflow `sample-images`:

```bash
gh run download <run> --repo tenir-dev/tenir -n sample-images -D ~/samples
TENIR_ONBOARD_SEED=~/onboard-seed suite/onboard.sh --reset <owner>/<name> WHERE --agent ~/samples
```

The workflow builds the sample agent `notes` with the build arguments the suite gives it, a second version of it that differs only in its version label and so in its digest, and the sample task `caller`, for `linux/amd64` and `linux/arm64`. It runs on a pull request that changes `fixtures/agents/` or the workflow, and by hand, where its input `team` names the team whose agent `caller` calls (`growth`, as `tenir onboard` names it, by default). It pushes nothing.

Before anything changes, the run checks the three layouts, that `crane` and `kubectl` are there, and that `caller` calls the run's team; otherwise it does not start, and says which input of the workflow to use. The agent part has twelve steps, each with its own log under `logs/agent/`, which holds every command with its output and the time it took. No whole answer of GitHub's API goes into a log, only what the test reads of it:

1. The test pushes the layouts with `crane` to the team's own path of the registry, `<registry>/team-<team>` unless `TENIR_ONBOARD_AGENT_REPOSITORY` names another, and checks each digest. `crane` runs with a Docker configuration of the run's own, made from `--registry-auth`, and a PATH with no credential helper on it.
2. The test reads the issuer that the cluster's service account tokens carry, for the summary. Ops let the team run agents: a pull request to the charter, in the person's name, adds the `mayRun` entry for agents, the team's `callers` in `agent-callers` and the registry's `pullSecret`, and the person makes that Secret in `tenir-door` and the team's runs namespace with `kubectl`. It merges once `tenir/verify` passes.
3. `tenir declare --agent`, Tenir's card, `tenir accept`.
4. Ops approve Tenir's pull requests for the agent platform's build and the agent's placement, with `gh pr review --approve`: only Tenir's own, only those titles, and only when every file is under `platform/<cluster>/` or `changelog/<cluster>/`. Anything else that waits for ops stops the run and is named.
5. Tenir tries the agent, lets its callers in by itself, and the door serves it.
6. A scenario that keeps a note, suspends the session and reads the note back, with `pass: 3 of 3`, proves the agent, and its status says kept, with the resume time the proof measured.
7. Pods call it through the door with `curl`: 201 and 200 for a caller it lists, 403 for one it does not.
8. A session left idle for its `suspendAfter` is suspended, and one GET resumes it with its note. The GET is sent again at once on any 503 that is not the agent's, and after what a `Retry-After` asks, and timed inside the pod from the first request sent to the answer. As Tenir's own resume check, the time counts only when nothing but Agent Substrate's `still resuming` came before the agent's answer; otherwise the step fails as not measured, and the summary says so, with the time all the same. A measured time over the agent's `resumeWithin` fails the step. The summary says separately whether the note was read back and the session's process started again.
9. The sample task `caller` is listed among the agent's callers, declared, and, once Tenir's card is there, its drafted file, with the agent named in `reach.agents`, is pushed onto the declaration, as the guide has a team change a draft. It is accepted and placed, and its run ends with 0, which the sample does only on the agent's answer.
10. The second image, named by its digest, is placed beside, proven and given to new sessions; a session of the first version still reads its note.
11. With a second worker ready, the worker pod that holds a session is deleted, and the next call of that session answers with its note from another worker. Where `/whoami` does not name the worker, one ready worker goes at a time, each followed by a call, until the session's process has started again; the summary says which pod held it and how many went.
12. `tenir status` says the agent and the task are kept.

Every wait has a limit and says, on it, what it last read. A step that fails keeps the workloads' status, Tenir's open pull requests with the gate's verdict on each, and the last lines of the keeper's log beside its log. Steps 1 to 6 are a chain; each later step runs once what it stands on passed, and the last always runs. The summary lists each step with its result and its time, and the run exits with 0 only when the task is kept and every step passed. It needs `crane` and `kubectl` besides what a run needs.

To run a failed run again from a step, keep its platform with `TENIR_ONBOARD_KEEP=1`, then name its folder and the step. Going on from a step keeps the platform and the run's Tenir folder at its end too, whatever `TENIR_ONBOARD_KEEP` says, and prints the command that takes them down:

```bash
TENIR_ONBOARD_RUN=~/.cache/tenir-onboard-test/<run> TENIR_ONBOARD_SEED=~/onboard-seed \
  suite/onboard.sh WHERE --agent ~/samples --agent-from <step>
```

It resets, installs and onboards nothing, and a step that finds its work done goes on. The steps are named `images`, `charter`, `declare`, `approve`, `served`, `proven`, `call`, `resume`, `task`, `version`, `worker` and `end`.

`suite/onboard/check.sh` runs the test against stand-ins of `tenir`, `gh`, Docker and the secret filter. Each case takes a few seconds:

- the task kept;
- each way a run fails or cannot start;
- a run stopped while the ruleset is lifted;
- a renewed sign-in;
- a seed made in another folder, or taken past the gate;
- the making of the seed;
- each way `--agent` is refused before anything changes, a run with `--agent` whose task is not kept or whose first agent step fails, and the agent part's own edits of the record's files and readings of GitHub's answers.

`BASH_UNDER_TEST=/bin/bash` runs the cases with macOS's own bash 3.2. The `onboard` workflow runs the cases on every pull request that changes the test.

Started by hand, the workflow runs the test itself on a GitHub runner, for the record its input names, from two secrets of the repository:

- `TENIR_ONBOARD_SEED`, the seed as `tar -czf - -C <seed> . | base64` prints it;
- `TENIR_ONBOARD_GH_TOKEN`, a token of an administrator of the seed's record, which `gh` signs in with.

A sign-in that a run renews on a runner goes with the runner, so the secret needs a new seed after such a run.
