# Contributing to Tenir

Thank you for helping. Tenir keeps other people's platforms working, so every change is held to one standard: it says what it does, a test or a scenario shows it, and the four checks pass. This page tells you how to get there.

## 📋 Table of contents

- [Code of conduct](#-code-of-conduct)
- [Ways to contribute](#-ways-to-contribute)
- [Getting started](#-getting-started)
- [Development workflow](#-development-workflow)
- [Testing](#-testing)
- [Changing a pack](#-changing-a-pack)
- [Commits and pull requests](#-commits-and-pull-requests)
- [Documentation](#-documentation)
- [What to expect](#-what-to-expect)
- [Licence](#-licence)

## 🤝 Code of conduct

Everyone taking part in Tenir follows the [Contributor Covenant](CODE_OF_CONDUCT.md). Report unacceptable behaviour to [conduct@tenir.dev](mailto:conduct@tenir.dev).

## 🎯 Ways to contribute

- **Report a bug.** Open an issue with the bug form. Say what you ran, what you expected and what happened, with Tenir's version (`tenir --version`) and the cluster's.
- **Ask for a feature.** Open an issue with the request form. Describe the problem before the solution.
- **Propose a pack.** A pack teaches Tenir to install and keep one more component. Open an issue with the pack form first, so that its requirements and its upgrade path can be agreed before you write it.
- **Fix an issue.** Issues labelled `good first issue` are small and well described. Say in the issue that you are taking it.
- **Improve the documentation.** Every page under [`docs/`](docs/) can be made clearer. A command that does not run as written is a bug.
- **Review a pull request.** A careful second reading is as valuable as code.

Security problems are not issues: follow [SECURITY.md](SECURITY.md).

## 🚀 Getting started

### Prerequisites

| Tool | Version | For |
| --- | --- | --- |
| Rust | pinned in [`rust-toolchain.toml`](rust-toolchain.toml); `rustup` installs it | everything |
| [`cargo-deny`](https://github.com/EmbarkStudios/cargo-deny) | latest | the licence and advisory check |
| Docker | with at least 6 CPUs and 8 GiB of memory | the end-to-end suite only |
| [kind](https://kind.sigs.k8s.io/), `kubectl` | recent | the end-to-end suite only |

### Clone and build

```bash
git clone https://github.com/tenir-dev/tenir.git
cd tenir
cargo build --workspace
```

The CLI is then at `target/debug/tenir`:

```bash
target/debug/tenir --help
```

### The layout

| Path | What it holds |
| --- | --- |
| [`crates/`](crates/) | The Rust workspace: the CLI, the keeper, the gate and the adapters to outside systems. |
| [`packs/`](packs/) | The packs Tenir ships: how each component is installed, checked, upgraded and removed. |
| [`schemas/`](schemas/) | JSON schemas of the record's files, generated from the code. |
| [`fixtures/`](fixtures/) | Records, gate cases and sample agents that the tests use. |
| [`suite/`](suite/) | The end-to-end suite, which runs Tenir against a real kind cluster. |
| [`docs/`](docs/) | The documentation. |

Each of these folders has a short README of its own.

## 🔄 Development workflow

1. **Open or find an issue** for anything larger than a typo, so the change is agreed before it is written.
2. **Fork the repository and create a branch** from `main`: `git switch -c fix/gate-reads-every-page`.
3. **Make the change, with its test.** A bug fix starts with a test that fails on `main`.
4. **Run the four checks.** Every commit passes them, and CI runs them again on the pull request:

   ```bash
   cargo fmt --check
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace
   cargo deny check
   ```

5. **Commit with a sign-off** and open a pull request, as [below](#-commits-and-pull-requests).

### Code guidelines

- **Lints are set once,** in the workspace's `Cargo.toml`. Do not silence one in code without a comment that says why; prefer `#[expect(...)]` to `#[allow(...)]`.
- **Errors say what to do.** An error a person reads names the thing that is wrong and, where it can, the fix.
- **No commented-out code, no `TODO` without an issue.** Write `TODO(#123)` or leave it out.
- **Every source file starts with the licence header:**

  ```rust
  // Copyright The Tenir Authors
  // SPDX-License-Identifier: Apache-2.0
  ```

  Shell scripts, YAML and Python files carry the same two lines with `#`. Files copied from another project keep that project's header and are listed in [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md). CI checks it.
- **British spelling** in code, comments and documentation (`behaviour`, `materialise`), as the code already uses.

## 🧪 Testing

### Unit and integration tests

`cargo test --workspace` runs every test that needs no cluster and no network. Snapshot tests use [insta](https://insta.rs/): when a change alters a snapshot on purpose, review it with `cargo insta review` and commit the new file. Never commit a `.snap.new` file.

The record's JSON schemas and [`docs/reference/record.md`](docs/reference/record.md) are generated from the code. After changing a record type, regenerate them and commit the result:

```bash
TENIR_UPDATE_SCHEMAS=1 cargo test -p tenir-record
```

Tests marked `#[ignore]` need a cluster or a live service. Each says in its comment what it needs.

### The end-to-end suite

The suite runs Tenir's keeper against a real kind cluster with Agent Substrate, AX and Argo CD, and drives it through pull requests on a local Git server. Each scenario builds what it needs from scratch, so a full run takes about an hour and a half; run the scenarios your change touches.

```bash
suite/run.sh first-task                 # one scenario, on a cluster it creates and removes
TENIR_SUITE_REUSE=1 suite/run.sh hold   # on a cluster that is already up
suite/run.sh                            # every scenario
```

The scenarios are listed in [`suite/src/scenarios/mod.rs`](suite/src/scenarios/mod.rs); each scenario's own file opens with a comment that says what it proves. Docker needs at least 6 CPUs and 8 GiB of memory: the suite's single node holds Agent Substrate, AX, Argo CD and a worker pool at once.

## 📦 Changing a pack

A pack change changes what Tenir installs on other people's clusters, so it is proven three ways:

1. **Render tests** in `crates/tenir-packs/tests/` show what the pack renders, as snapshots. Review every changed line.
2. **The gate's cases** in `fixtures/gate/` show how the gate judges a change to the pack's output, when the change's class or undo matters.
3. **A suite scenario** shows the component installed, checked and, for an upgrade, moved and undone on a real cluster. Say in the pull request which scenarios you ran and paste the end of their output.

New or moved images are pinned by digest. The pack workflows build Tenir's own images from upstream source; see [`docs/reference/packs.md`](docs/reference/packs.md).

## 📝 Commits and pull requests

### Commit messages

- The subject follows [Conventional Commits](https://www.conventionalcommits.org/): `type(scope): what changes`, in the imperative, under 72 characters. For example `fix(gate): count only the gate app's check run`.
- The body says why the change is needed and what it changes, in plain words. Name no internal ticket or plan; the message is public for good.
- **Every commit is signed off** under the [Developer Certificate of Origin](https://developercertificate.org/): `git commit -s` adds `Signed-off-by: Your Name <you@example.com>`. CI refuses a commit without it.
- A coding tool is never a commit's co-author. If a tool helped write the change, say so in the pull request's description and name the tool.

### Pull requests

- One change per pull request. A refactor and a fix are two.
- Fill in the template: what changes, why, and how you proved it.
- Keep the branch up to date with `main` by rebasing.
- Pull requests are squashed into `main`, with the pull request's title as the commit's subject.

### Before you ask for a review

- [ ] The four checks pass.
- [ ] New behaviour has a test, and a fix has a test that failed before it.
- [ ] Snapshots that changed were reviewed line by line.
- [ ] The documentation says what the change does, if a user can see it.
- [ ] Every commit is signed off.

## 📚 Documentation

The documentation lives in [`docs/`](docs/) and is written for someone who has never heard of Tenir. It says only what the current release does. Every command runs as written; if it does not, that is a bug. A change to a part, a flow or a namespace changes its page of the [architecture](docs/architecture.md) in the same pull request. A design decision that shapes the project goes into a decision record under [`docs/adr/`](docs/adr/).

## ⏳ What to expect

Tenir has one maintainer today. A pull request gets a first answer within a week, and an issue within two. A change that breaks a guarantee in the [security model](docs/security-model.md) is refused, however useful, until the model changes with it. See [MAINTAINERS.md](MAINTAINERS.md) for how decisions are made.

## 📜 Licence

Tenir is licensed under the [Apache License, Version 2.0](LICENSE). By contributing, you agree that your contributions are licensed the same way, and your sign-off certifies the [Developer Certificate of Origin](https://developercertificate.org/).
