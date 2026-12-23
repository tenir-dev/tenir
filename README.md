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

You need a Kubernetes cluster of your own, a registry of your own and a bucket for snapshots in a store that Agent Substrate's object-store plugin speaks, as [its operator guide](https://github.com/agent-substrate/substrate/blob/v1.0.1/docs/guides/operator-install.md#snapshot-storage) lists; for now not Cloud Storage's S3 interface, which refuses its uploads ([#184](https://github.com/tenir-dev/tenir/issues/184), a fault of the plugin's, [agent-substrate/substrate#4086](https://github.com/agent-substrate/substrate/issues/4086)). The cluster can be any provider's, or kind, k3d or minikube on a laptop. You need no paid GitHub plan and no runner: the gate runs on GitHub's own runners, and the keeper enforces it on every account. Tenir reads no registry credential and writes none: you make the registry's Secret in `tenir-system`, with the rights you choose, and onboarding names it and waits for it. The cluster's nodes must read the registry themselves, because Agent Substrate's `atelet` pulls sandbox images through the node's credentials or anonymously, never through a pull secret.

```bash
curl -fsSL https://dl.tenir.dev/install.sh | bash    # installs tenir, checked against the release's sums
kubectl --context <yours> create namespace tenir-system   # the registry's push credentials, in a Secret you make
kubectl --context <yours> -n tenir-system create secret generic tenir-registry-push \
  --type=kubernetes.io/dockerconfigjson --from-file=.dockerconfigjson=<Docker configuration>
kubectl --context <yours> create namespace ate-system     # the bucket's keys, in a Secret you make
kubectl --context <yours> -n ate-system create secret generic snapshot-keys --from-env-file=<keys file>
tenir onboard --context <yours> --registry <yours> \
  --snapshot-setting storage.snapshotLocation=s3://<bucket>/ --snapshot-plugin-env ATE_STORAGE_BACKEND=s3 \
  --snapshot-plugin-env AWS_ENDPOINT_URL=<url> --snapshot-secret snapshot-keys
```

That takes your cluster, a record behind the gate and a sample task kept. Tenir passes the bucket's settings on to Agent Substrate unchanged and never reads the Secret of its keys, nor the registry's. `tenir preflight` checks each requirement first.

With a coding agent, such as Claude Code, give it this and answer what it asks:

```text
Install Tenir with `curl -fsSL https://dl.tenir.dev/install.sh | bash`, then run `tenir onboard guide` and follow it.
```

The [quickstart](docs/quickstart.md) says what you need in full, what you will click and what you have at the end. To take each step yourself instead, follow [onboarding by hand](docs/guides/onboarding-by-hand.md).

---

You can't give an AI agent the keys to your cluster. One wrong step, and production is gone.
Tenir is built so that you never have to:

- **Every change is a pull request.** Tenir writes nothing to your cluster outside its own namespaces. Every other change is a commit to a Git repository you own, applied by the GitOps engine you already trust.
- **A gate that knows your rules.** A check in your own CI, `tenir verify`, judges each change against your charter: what Tenir may do alone, what needs the team's or ops' approval, and what it must never do. The keeper also judges every commit on `main`, and Argo CD applies only the last one that passed. So the gate holds where GitHub does not enforce it, and when the model is wrong. On a real cluster, the keeper has refused a bad commit once; its other refusals are tested against stand-ins.
- **The record is the platform.** The charter, the workloads, the platform and every step's evidence live in Git. Remove Tenir and your runs keep going; the repository alone rebuilds the platform.

## 🔍 How it works

You point Tenir at an agent's container image. Tenir proposes what it will keep true. You accept, and Tenir builds and keeps the rest, one reviewed pull request at a time.

1. **Point.** `tenir declare` opens a pull request that hands Tenir an image. For a task, Tenir reads the image and, once the cluster has a platform, wraps it with AX's runner and runs it once in a sandbox, to measure what it needs. With `--agent`, the image serves HTTP, and Tenir copies it into your registry, reads it, and, where the trial needs nothing a person must approve, tries it once. [Your first agent](docs/guides/first-agent.md) takes it from there to callers.
2. **Propose.** Tenir completes the workload's file in the same pull request and posts a card: what it will keep true, what the workload may reach and use, what is not covered, and what needs ops.
3. **Accept.** `tenir accept` approves and merges the pull request in your name, once the gate, `tenir verify` in your own CI, has judged it against your charter. What goes beyond your team's share or reach waits for ops.
4. **Build.** Tenir assembles the platform the workload needs: [Argo CD](https://argo-cd.readthedocs.io/) unless your charter reuses the one already there, [Agent Substrate](https://github.com/agent-substrate/substrate) with its [gVisor](https://gvisor.dev/) sandboxes, a worker pool and [AX](https://github.com/google/ax). On an empty cluster the whole platform is one pull request, and the gate judges each of its steps by its own class. Once it merges, Argo CD applies the steps in order, and Tenir checks each and records the evidence. Every later change is a pull request for each step.
5. **Prove.** Tenir places the workload and runs its scenarios, each in a fresh sandbox. When they pass at the rate you set, the workload is kept. For an agent that serves, the scenarios are requests to fresh sessions through the door, and the agent is kept once they pass, as [your first agent](docs/guides/first-agent.md#prove-it-with-scenarios) shows.
6. **Keep.** Every run is checked: its time, exit code, memory and the hosts it was refused. Tenir repairs what the charter lets it repair alone, asks the crew that owns the rest, and records the evidence in the changelog.

```mermaid
flowchart TB
  accTitle: How Tenir works
  accDescr: You, ops and your teams, open pull requests on your record repository and approve them. The keeper, which runs in your cluster, opens pull requests of its own on the same repository. The gate, tenir verify in your CI, judges every pull request against your charter. Argo CD applies what merges to your cluster, where AX and Agent Substrate run your agents in gVisor sandboxes. The keeper checks every run, proves each workload, and repairs through pull requests.

  you([you: ops and your teams])
  gate[the gate: tenir verify, in your CI]
  keeper[the keeper, in your cluster]
  record[(your record repository)]
  argocd{{Argo CD}}
  platform{{your agents, on AX, Agent Substrate and gVisor}}

  you -->|declare, accept, approve| record
  gate -->|judges every pull request| record
  keeper -->|pull requests| record
  record -->|what merges| argocd
  argocd -->|applies| platform
  keeper -->|checks runs, proves| platform
```

Everything outside Tenir's own namespaces reaches your cluster as a pull request that the gate passed and Argo CD applied. The [architecture](docs/architecture.md) shows each part and each step in detail.

## 🔒 Safe to let in

- **No cluster-wide write access.** The keeper writes only in Tenir's own namespaces and the runs namespaces it renders. Everything else reaches the cluster as a merged commit.
- **Runs in sandboxes.** Each run is an AX task in a gVisor sandbox, with a CPU and memory allocation from its team, and egress limited to the hosts and models its reach names.
- **Secrets stay out of the model.** What the drafting engine reads is passed through a secret filter first; credentials reach a run only through the gateway that injects them.
- **People stay in charge.** `tenir hold` stops every change once its pull request is merged, `tenir pin` keeps a component at a version, and every decision Tenir cannot take alone waits for the person the charter names.

The [security model](docs/security-model.md) says exactly who may do what, and lists plainly what this release does not protect against.

## 🧠 The model drafts, code decides

Tenir uses a language model only to draft: a workload's card, a decision's explanation. Every decision that changes something is made by code, from the charter and the evidence, and judged again by the gate. A wrong draft costs a review comment, not an outage.

## 📦 Installation

### The install line

```bash
curl -fsSL https://dl.tenir.dev/install.sh | bash
```

It installs the newest release for Linux (amd64, arm64) or macOS (arm64), after checking it against the release's `SHA256SUMS`, and needs no GitHub sign-in. To install one release, name it: `curl -fsSL https://dl.tenir.dev/install.sh | TENIR_VERSION=<version> bash`.

### Release binaries

Binaries for Linux (amd64, arm64) and macOS (arm64), with checksums, are attached to each [release](https://github.com/tenir-dev/tenir/releases). The first release from this repository is 0.4.1.

```bash
VERSION=0.9.0 PLATFORM=linux-amd64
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
| `tenir onboard` | Takes your own cluster, through a context of your kubeconfig, and a registry of yours to a task that Tenir keeps; `tenir onboard discover` first, which only reads. It creates no cluster and no registry. |
| `tenir preflight` | Reads what a cluster offers and judges it against what the platform needs. |
| `tenir init` | Writes the starting files of a record repository: the charter, the gate's workflow, code owners. |
| `tenir install` | Prints the manifests that start Tenir on a cluster, or applies them; with `--uninstall`, prints how to remove Tenir. |
| `tenir copy-images` | Copies every image the release runs into a registry of yours, by digest. |
| `tenir login`, `tenir logout`, `tenir whoami` | Signs you in through Tenir's GitHub app, signs you out, says who is signed in. |
| `tenir declare` | Declares an image as a team's workload, in a pull request in your name; with `--agent` and `--caller`, an image that serves HTTP, as an agent. |
| `tenir accept` | Accepts a drafted workload: commits Tenir's draft to its pull request, then approves and merges it, in your name. |
| `tenir status` | Shows the platform, or one workload's card, state, runs and decisions. |
| `tenir run`, `tenir runs` | Starts a run of a task on demand; lists a task's recent runs. An agent has no runs. |
| `tenir decide` | Answers a decision in your name. |
| `tenir retire` | Retires a task, in a pull request in your name; Tenir takes it off the platform. It does not take a placed agent off. |
| `tenir hold`, `tenir release`, `tenir pin` | Stops every change, lets Tenir change the cluster again, keeps a component at a version. Ops only. |
| `tenir verify` | The gate: checks a change to a record repository against its charter. |

`tenir --help` lists the commands in the order you meet them, and `tenir help <command>` gives a command's flags, with an example for most. The [CLI reference](docs/reference/cli.md) has every command and flag.

## 📍 Project status

Tenir is **alpha**. What is proven, and where:

- **Tested on kind,** by an end-to-end suite of 26 scenarios: building the platform from empty in one pull request, a build that fails midway and is undone whole, adopting an existing install, keeping tasks, faults and conflicts, upgrades with undo, holding, removing Tenir, rebuilding the platform from the record alone, and keeping an agent that serves callers through the door, on two nodes: its first answers and its call to another agent (`agent-first`), a session's life (`agent-sessions`), a worker lost under a session (`agent-fault-worker`), a new version of the agent, proven beside the one that serves before new sessions get it (`agent-version`), Tenir removed while it serves (`agent-remove-tenir`), an upgrade of Agent Substrate under it (`agent-upgrade`) and a task's run that calls it (`agent-called-by-task`). On 0.9.0's code, on GitHub's runners with kind clusters of two nodes, 25 of the 26 passed. `rebuild-from-record` failed for want of room, and has no recorded pass on GitHub's runners: it builds a second cluster on the same machine, and a whole platform asks for about 6 CPUs where the runner has 4. Rebuilding from the record needs a larger machine, and has not passed on GitHub's runners. The 18 of release 0.5.0 passed in one run on a fresh cluster. Two of them judge a run killed at its memory limit, and need a kernel that counts memory pressure: on a kernel that does not, the suite reports them as not run, and a release's acceptance needs them run.
- **On Google Kubernetes Engine,** `tenir onboard`, in test builds of Tenir, took a GKE cluster from empty to the sample task kept four times before release 0.8.0. The last of those runs had no help while it ran, and took 12 minutes and 42 seconds. The cluster had one amd64 node, Google's Artifact Registry held the images, GitHub's own runners ran the gate, and no Docker was on the PATH of the Mac that ran it. Tenir uploaded its own image, and Agent Substrate kept its snapshots in an S3-compatible store that the test ran in the cluster. Ops' two approvals were given by the test. Two things were done before: the two GitHub apps were made, and the cluster's default storage class was changed, because Agent Substrate's database asks for a 500 GiB disk.
- **An upgrade, on that cluster:** a test build of Tenir moved itself to a later build, then moved Agent Substrate and its workers from v1.0.0 to v1.0.1. It took 14 pull requests, and ops approved 13 of them; the test gave the approvals. The workers moved before the database's backup, and the backup ended before the API server moved. The install's Job ran again only at the last step. The sample task stayed kept and ran after the upgrade. Nothing was done by hand on the cluster.
- **A refused commit, on that cluster:** a commit that turns a task's sandbox off was pushed straight to the record's `main`, with the ruleset off for three seconds. The keeper refused it, opened a decision, and the cluster stayed on the last commit that passed.
- **The released 0.8.2, on two GKE nodes:** on 2026-12-10, `tenir onboard` took a cluster of two `e2-standard-4` nodes from empty to the sample task kept, with the registry's Secrets made with `kubectl`, the images copied with `tenir copy-images`, and the Artifact Registry repository as the mirror. It waited for a missing Secret and for `TENIR_REGISTRY_AUTH`, wrote no registry Secret, and made the sample's image with a Job on the cluster. The platform did not fit on one node, and spread over both with nothing Pending; `atelet` pulled from the private repository through the nodes' credential provider on each. Cloud Storage's S3 interface refused Agent Substrate's snapshot uploads ([#184](https://github.com/tenir-dev/tenir/issues/184)), and onboarding could not check the private mirror before the copy. The [GKE guide](docs/guides/gke.md) has the details.
- **An agent, on GKE:** on 2026-12-19, `suite/onboard.sh --agent` took a one-node cluster from empty to an agent kept and called, with nothing done by hand, in 1 hour 17 minutes, with a build of `main`. A pod its callers name got `201` and `200` through the door and one it does not list got `403`; a session suspended after 10 minutes resumed with its note; a new version was proven beside the one that serves; a replaced worker's session answered 4 seconds later. The same test then ran again with the release's candidate build, `tenir 0.9.0`, on a new cluster, and all twelve of its agent steps passed. The [GKE guide](docs/guides/gke.md#agents-on-gke) has the details.
- **The keeper inside the cluster, on kind:** as `tenir install` deploys it, it has built the platform and kept a task, its record on GitHub behind the gate. It did so with release 0.6.0, the way [onboarding by hand](docs/guides/onboarding-by-hand.md) still describes, and in test builds with the whole build in one pull request (`suite/gate/build.sh`) and through `tenir onboard`. That `tenir onboard` made its own kind cluster and needed Docker. The one in this release takes the cluster you give it, needs no Docker, and has been seen on GKE only. The suite's scenarios run the keeper in the suite's own process.
- **The gate on GitHub:** every case of the gate's fixtures ran as a pull request on a record repository with the ruleset, the protected environment and both apps, with release 0.6.0 (`suite/gate/run.sh`). All but two were judged as expected. One fails closed, because the images it places are made up and the gate reads each one from the registry. The other needs three people. GitHub or the gate refused each of the seven ways around it that were tried.
- **Not yet:** a production cluster, more than two nodes, a sandbox resumed on another node, a Kubernetes other than GKE and kind, an upgrade that changes the database (a minor release), an undo or a restore on GKE, a snapshot written to a store outside the cluster, or to a bucket of a real provider over TLS (Cloud Storage's S3 interface refused them, [#184](https://github.com/tenir-dev/tenir/issues/184)), and drafting against real models (the suite uses a stand-in).

The [roadmap](ROADMAP.md) says what comes next, and the [security model](docs/security-model.md) lists every known limit.

## 📚 Documentation

- [Quickstart](docs/quickstart.md) · [Concepts](docs/concepts.md) · [Architecture](docs/architecture.md) · [Security model](docs/security-model.md)
- Guides: [your first workload](docs/guides/first-workload.md) · [your first agent](docs/guides/first-agent.md) · [onboarding by hand](docs/guides/onboarding-by-hand.md) · [GKE](docs/guides/gke.md) · [setting up the gate](docs/guides/gate-setup.md) · [Tenir in Slack](docs/guides/slack.md) · [Tenir's console](docs/guides/console.md) · [upgrading](docs/guides/upgrading.md) · [uninstalling](docs/guides/uninstalling.md)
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
