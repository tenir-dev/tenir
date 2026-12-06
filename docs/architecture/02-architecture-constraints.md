# 2. Architecture constraints

This page lists what Tenir has to work within: what it builds on, what a cluster and a Git host must offer, and how the project itself works. It is for operators checking whether Tenir fits their cluster, and for contributors who want to know which limits are not theirs to change.

## What Tenir builds on

| Constraint | What follows | Source |
| --- | --- | --- |
| Tasks run on [Agent Substrate](https://github.com/agent-substrate/substrate) and [AX](https://github.com/google/ax), in gVisor sandboxes | Tenir installs and keeps them rather than running agents itself. Some of their behaviour is not written down, so Tenir measured it first. | [How the upstream projects behave](../reference/upstream.md) |
| AX has no releases and publishes no images | The AX pack pins a commit, and Tenir's own workflow builds AX's images at that commit. | [Releasing](../contributing/releasing.md#the-packs-images) |
| AX's API checks no caller | A network policy that admits only Tenir's labelled clients is AX's only guard, and Tenir's code keeps teams apart. | [Security model](../security-model.md#ax-and-agent-substrate) |
| Agent Substrate publishes no installer image, and its installer needs cluster-admin | Tenir builds the installer's image, and runs it as Jobs in `tenir-install` under a cluster-admin account that only those Jobs use. | [Pack format](../reference/packs.md#the-packs-tenir-ships) |
| Agent Substrate chooses its snapshot storage in its base manifests, with no setting | Tenir's installer image patches them, so that the settings and plugin environment that the charter passes on, and the Secret it names, reach both object-store sidecars. Tenir keeps no list of stores: the plugin speaks S3 and GCS, and a store it cannot speak is upstream's to add. | [Snapshot storage](../reference/upstream.md#snapshot-storage), [decision record 0015](https://github.com/tenir-dev/tenir/pull/215) |

## What a cluster must offer

| Constraint | Source |
| --- | --- |
| Kubernetes 1.36 or 1.37, the releases Agent Substrate `v1.0.1` supports | The Agent Substrate pack's requirements; [`tenir preflight`](../reference/cli.md#tenir-preflight) checks them |
| Nodes on amd64 or arm64, the architectures the packs' images exist for | [Onboarding by hand](../guides/onboarding-by-hand.md#what-you-need) |
| A Linux kernel 6.7 or newer, or 6.6.23 or newer in the 6.6 series, for Agent Substrate's image cache | The Agent Substrate pack's requirements |
| The features `ClusterTrustBundle`, `ClusterTrustBundleProjection` and `PodCertificateRequest`, with `certificates.k8s.io/v1beta1` | [Onboarding by hand](../guides/onboarding-by-hand.md#2-have-a-cluster-a-registry-and-a-bucket) |
| Room for the platform: about 5 CPUs and 6 GiB of requests, 2.3 CPUs and 1.8 GiB of them Agent Substrate's | [Agent Substrate's requests as Tenir installs it](../reference/upstream.md#agent-substrates-requests-as-tenir-installs-it) |
| A registry the nodes can pull from: without signing in, or with the nodes' own credential provider; over TLS, but for a registry on the node itself | [Private images on kind](../reference/upstream.md#private-images-on-kind) |
| A network plugin that enforces network policies, which carry AX's guard and the engine's limits | [Security model](../security-model.md#reach-secrets-and-the-network) |

## What the Git host must offer

| Constraint | What follows | Source |
| --- | --- | --- |
| GitHub is the only Git host | The keeper refuses any other. The record's branch is `main`, which the keeper reads and merges into. | [`tenir keeper`](../reference/cli.md#tenir-keeper) |
| The gate binds on every account | The keeper judges each commit on `main` with the gate's own judgement and applies only what passed. A ruleset and a protected environment add GitHub's own enforcement where the plan allows them; no paid plan and no runner of the person's is needed. | [Setting up the gate](../guides/gate-setup.md) |
| Argo CD is the only GitOps engine | Tenir installs Argo CD, or adds its projects and applications to the one already there. | [Decision record 0006](../adr/0006-outside-systems-through-adapters.md) |
| A record holds one charter | One record keeps one cluster. | [Concepts](../concepts.md#the-charter) |

## How the project works

| Convention | Source |
| --- | --- |
| Tenir is one Rust workspace, on the Rust version that `rust-toolchain.toml` pins, with its lints set once in the workspace's `Cargo.toml` | [Development](../contributing/development.md) |
| Licensed under Apache 2.0; every dependency's licence and advisories are checked against `deny.toml`, and every source file carries the licence header | [CONTRIBUTING.md](../../CONTRIBUTING.md#code-guidelines) |
| Every commit is signed off under the Developer Certificate of Origin, and its subject follows Conventional Commits | [CONTRIBUTING.md](../../CONTRIBUTING.md#commit-messages) |
| Every change passes the four checks, and a fix comes with a test that failed before it | [CONTRIBUTING.md](../../CONTRIBUTING.md#-development-workflow) |
| No test result may depend on the day it runs | [Testing](../contributing/testing.md) |
| British spelling, in code and documentation; the documentation says only what the current release does | [CONTRIBUTING.md](../../CONTRIBUTING.md#-documentation) |
| Tenir has one maintainer today | [CONTRIBUTING.md](../../CONTRIBUTING.md#-what-to-expect) |
