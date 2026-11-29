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

Requirements: Docker with at least 8 GiB of memory, kind and kubectl. A full run takes about an hour and a half. The `suite` workflow runs chosen scenarios on GitHub's runners on demand.

`conflict-allocation` and `engine-eval` also need the node's kernel to count memory pressure (PSI), so that a run killed for memory is known as such. Where the kernel does not, the suite reports the two as not run, with the reason, runs the rest, and exits with 3 rather than 0; the [suite's README](../../suite/README.md) says why and what the statuses mean.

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
