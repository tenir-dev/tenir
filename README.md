<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/tenir-lockup-on-dark.svg">
    <img src="assets/tenir-lockup-on-light.svg" alt="Tenir" width="320">
  </picture>
</p>

<h3 align="center">You build the AI. Tenir keeps it working.</h3>

<p align="center">
An open source agent that builds, runs and keeps the platform your AI agents need, on your own Kubernetes cluster. Every change it makes is a pull request that your rules judge and your people approve.
</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/licence-Apache%202.0-blue.svg?style=flat-square" alt="Licence: Apache 2.0"></a>
  <img src="https://img.shields.io/badge/rust-1.100-orange.svg?style=flat-square&logo=rust" alt="Rust 1.100">
  <img src="https://img.shields.io/badge/status-alpha-yellow.svg?style=flat-square" alt="Status: alpha">
  <a href="docs/README.md"><img src="https://img.shields.io/badge/docs-read-0A84FF.svg?style=flat-square" alt="Documentation"></a>
</p>

### Try Tenir

```bash
tenir preflight --context kind-tenir --json > preflight.json    # what your kind cluster offers
cd record                                                       # a clone of your record repository
tenir init --cluster lab --ops <your-login> --from-preflight ../preflight.json   # its charter
tenir install --cluster lab --repository https://github.com/<owner>/record.git > ../install.yaml
tenir declare ghcr.io/acme/notes-agent:1.0 --team growth        # hand Tenir an agent
```

The [quickstart](docs/quickstart.md) walks through it on a kind cluster, step by step. It cannot be finished on kind yet: the keeper that `tenir install` deploys still lacks two kind-specific settings, which Tenir's own end-to-end suite supplies. The quickstart says exactly what is missing.

---

You can't give an AI agent the keys to your cluster. One wrong step, and production is gone.
Tenir is built so that you never have to:

- **Every change is a pull request.** Tenir writes nothing to your cluster outside its own namespaces. Every other change is a commit to a Git repository you own, applied by the GitOps engine you already trust.
- **A gate that knows your rules.** A required check in your own CI, `tenir verify`, judges each change against your charter: what Tenir may do alone, what needs the team's or ops' approval, and what it must never do. It holds even when the model is wrong.
- **The record is the platform.** The charter, the workloads, the platform and every step's evidence live in Git. Remove Tenir and your runs keep going; the repository alone rebuilds the platform.

## 🔍 How it works

You point Tenir at an agent's container image. Tenir proposes what it will keep true. You accept.

1. **Point.** `tenir declare` hands Tenir an image. Tenir inspects it and measures a trial run in a sandbox.
2. **Propose.** Tenir drafts the workload and shows it as a card on the pull request: what it will keep true, what it may reach and use, what is not covered, and what needs ops.
3. **Build.** Once you accept, Tenir assembles the platform the workload needs through pull requests: [gVisor](https://gvisor.dev/), [Agent Substrate](https://github.com/agent-substrate/substrate), a worker pool and [AX](https://github.com/google/ax), each installed by a pack and checked step by step.
4. **Keep.** Every run is checked: its time, exit code, memory and the hosts it was refused. Tenir repairs what it may repair alone, asks the people the charter names for the rest, and records the evidence in the changelog.

```text
  you ── tenir declare / accept ──▶ record repository (Git) ◀── pull requests ── keeper
                                          │   ▲                                     │
                            GitOps engine │   │ tenir verify (the gate, in your CI) │ checks,
                                          ▼   │                                     │ repairs
                                    your Kubernetes cluster ◀───────────────────────┘
                                  gVisor · Agent Substrate · AX · your agents
```

## 🔒 Safe to let in

- **No cluster-wide write access.** The keeper writes only in Tenir's own namespaces and the runs namespaces it renders. Everything else reaches the cluster as a merged commit.
- **Runs in sandboxes.** Each run is an AX task in a gVisor sandbox, with a CPU and memory allocation from its team, and egress limited to the hosts and models its reach names.
- **Secrets stay out of the model.** What the drafting engine reads is passed through a secret filter first; credentials reach a run only through the gateway that injects them.
- **People stay in charge.** `tenir hold` stops every change at once, `tenir pin` keeps a component at a version, and every decision Tenir cannot take alone waits for the person the charter names.

The [security model](docs/security-model.md) says exactly who may do what, and lists plainly what this release does not protect against.

## 🧠 The model drafts, code decides

Tenir uses a language model only to draft: a workload's card, a decision's explanation. Every decision that changes something is made by code, from the charter and the evidence, and judged again by the gate. A wrong draft costs a review comment, not an outage.

## 📦 Installation

### Release binaries

Binaries for Linux (amd64, arm64) and macOS (arm64), with checksums, are attached to each [release](https://github.com/tenir-dev/tenir/releases). The first release from this repository is 0.4.1; until it is published, install from source.

```bash
VERSION=0.4.1 PLATFORM=linux-amd64
curl -sSfLO "https://github.com/tenir-dev/tenir/releases/download/v${VERSION}/tenir-${VERSION}-${PLATFORM}.tar.gz"
curl -sSfLO "https://github.com/tenir-dev/tenir/releases/download/v${VERSION}/SHA256SUMS"
sha256sum --ignore-missing -c SHA256SUMS
tar -xzf "tenir-${VERSION}-${PLATFORM}.tar.gz" && sudo install tenir /usr/local/bin/
```

The keeper's image is `ghcr.io/tenir-dev/tenir`. Each release's notes name it by digest; pass that reference to `tenir install --image` to pin it.

### From source

```bash
git clone https://github.com/tenir-dev/tenir.git && cd tenir
cargo install --locked --path crates/tenir
```

Rust is pinned in [`rust-toolchain.toml`](rust-toolchain.toml); `rustup` picks it up.

## 🚀 Usage

| Command | What it does |
| --- | --- |
| `tenir preflight` | Reads what a cluster offers and judges it against what every pack needs. |
| `tenir init` | Writes the starting files of a record repository: the charter, the gate's workflow, code owners. |
| `tenir install` | Prints the manifests that start Tenir on a cluster. |
| `tenir declare` | Declares an image as a team's workload, in a pull request in your name. |
| `tenir accept` | Accepts a drafted workload: approves and merges its pull request in your name. |
| `tenir status` | Shows the platform, or one workload's card, state, runs and decisions. |
| `tenir run`, `tenir runs` | Starts a run on demand; lists a workload's recent runs. |
| `tenir decide` | Answers a decision in your name. |
| `tenir hold`, `tenir release`, `tenir pin` | Stops every change, lets Tenir change the cluster again, keeps a component at a version. Ops only. |
| `tenir verify` | The gate: checks a change to a record repository against its charter. |

The [CLI reference](docs/reference/cli.md) has every command and flag.

## 📍 Project status

Tenir is **alpha**. What is proven, and where:

- **Tested on kind,** by an end-to-end suite of 17 scenarios: building the platform from empty and adopting an existing install, keeping tasks, faults and conflicts, upgrades with undo, holding, removing Tenir, and rebuilding the platform from the record alone. The full set has not yet passed in one run on a released build.
- **The gate's rules** are tested case by case. Running them through GitHub's own rulesets and protected environments is the next step.
- **Not yet:** a production cluster beyond kind, long-running agents as services, and drafting against real models (the suite uses a stand-in).

The [roadmap](ROADMAP.md) says what comes next, and the [security model](docs/security-model.md) lists every known limit.

## 📚 Documentation

- [Quickstart](docs/quickstart.md) · [Concepts](docs/concepts.md) · [Architecture](docs/architecture.md) · [Security model](docs/security-model.md)
- Guides: [setting up the gate](docs/guides/gate-setup.md) · [upgrading](docs/guides/upgrading.md) · [uninstalling](docs/guides/uninstalling.md)
- Reference: [CLI](docs/reference/cli.md) · [the record](docs/reference/record.md) · [packs](docs/reference/packs.md)
- [Design decisions](docs/adr/README.md)

## 🤝 Contributing

Contributions are welcome: bug reports, packs, documentation and code. Read [CONTRIBUTING.md](CONTRIBUTING.md) to build, test and send a change, and follow the [code of conduct](CODE_OF_CONDUCT.md). For help, see [SUPPORT.md](SUPPORT.md). Report security problems privately, as [SECURITY.md](SECURITY.md) explains.

## 💬 The name

_Tenir_ is French for to hold and to keep, as in _tenir une promesse_, to keep a promise. The logo is a tenon seated in its mortise: the joint that holds two parts together without glue or nails.

## 📜 Licence

Tenir is licensed under the [Apache License, Version 2.0](LICENSE). Parts copied from other projects keep their own licences; see [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).

---

<p align="center">
If Tenir keeps something working for you, a ⭐ on GitHub helps others find it.
</p>
