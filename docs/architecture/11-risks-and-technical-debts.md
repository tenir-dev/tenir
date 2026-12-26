# 11. Risks and technical debts

This page lists what Tenir does not protect against and what it has not proven yet, most serious first, with what the roadmap does about each. It is for operators weighing the risk of letting Tenir in, and for contributors looking for the work that matters most. Each item is said in full in the [security model](../security-model.md#what-tenir-does-not-protect-against), which this page only points to.

## Risks

| Risk | In short | On the roadmap |
| --- | --- | --- |
| [A repository where GitHub does not enforce the gate](../security-model.md#people-and-github) | Where the plan allows no ruleset and no environment, nothing on GitHub stops a merge the gate never passed. The keeper judges each commit on `main` itself and pins Argo CD to the last one that passed, so such a commit is not applied; it holds Tenir's changes until `main` passes again. | |
| [The gate proven on one repository](../security-model.md#people-and-github) | The gate's cases ran on GitHub with both apps and a ruleset on one record repository, with release 0.6.0; a case that needs three people has not. | |
| [Who pushed is what GitHub's activity says](../security-model.md#people-and-github) | The gate counts everyone who pushed to a pull request, but a fork's pushes and those older than GitHub keeps are not seen, and it cannot tell who changed what: once someone else pushed to a pull request of Tenir's, all of it needs the approval that it would need as theirs. | |
| [The judging image by tag](../security-model.md#people-and-github) | Whoever can push a tag to Tenir's image repository decides what judges every pull request. | [The judging image pinned by digest](../../ROADMAP.md#now-ready-for-a-real-cluster) |
| [The gate without a ruleset](../security-model.md#the-gate-without-a-ruleset) | Where the owner's plan allows no ruleset on a private repository, as on a free account, GitHub does not stop a push to the default branch, or the merge of a pull request whose check did not pass: the keeper alone keeps such a commit from the cluster. | |
| [Tenir's own image by tag](../security-model.md#the-keeper-and-the-jobs-it-starts) | Without `tenir install --image` and a digest, whoever can push the release tag decides what runs as the keeper. | |
| [A keeper that is taken over](../security-model.md#the-keeper-and-the-jobs-it-starts) | It can act as Tenir on GitHub, change anything in AX, start Jobs that mount Tenir's Secrets or a team's credentials, and read most of the cluster, but not get a change past an enforced gate. | |
| [The keeper's endpoints have no sign-in](../security-model.md#the-keeper-and-the-jobs-it-starts) | Anything that reaches port 8080 can read the keeper's state and start a run of any workload. | |
| [AX checks no caller](../security-model.md#ax-and-agent-substrate) | Anything that passes AX's network policy reaches every team's tasks and the Secrets AX reads. | |
| [Agent Substrate's privileges](../security-model.md#ax-and-agent-substrate) | gVisor alone separates an agent from a worker that runs as root with `SYS_ADMIN` and `NET_ADMIN`, and the installer's cluster-admin binding stays. | |
| [A run's result comes from its log](../security-model.md#ax-and-agent-substrate) | An agent can print a line that looks like the runner's exit record, and teams share one worker pool's log. | |
| [Reach is by host name](../security-model.md#reach-secrets-and-the-network) | A workload that may reach a host may reach all of it, with its credential, and a trial reaches the hosts its declaration names before the gate has judged them. | |
| [Network policies need a plugin that enforces them](../security-model.md#reach-secrets-and-the-network) | AX's only guard and the engine's limits do nothing where the network plugin does not enforce them. | |
| [The secret filter matches patterns](../security-model.md#reach-secrets-and-the-network) | It finds only what gitleaks' and Stakpak's rules know, and some text, such as a run's log on the keeper's endpoints, does not pass through it. | |
| [Token spend is not capped, and images are not judged](../security-model.md#reach-secrets-and-the-network) | Nothing meters a run's tokens, and Tenir does not scan images or judge what an agent does inside its reach. | |
| [A draft can be steered by its image](../security-model.md#drafts-and-the-model) | Within the team's own limits, what the person accepts is what runs. | |
| [Ops act alone](../security-model.md#people-and-github) | Any one person in ops can change the charter and approve any change; whoever holds a person's GitHub sign-in acts as them; a secret committed to the record stays in its history. | |
| [One waiting change stops the rest](../security-model.md#availability) | While one of Tenir's changes waits for its gate or an approval, nothing else is placed, proven or repaired. One that the record no longer leads to is withdrawn. | [Work goes on while a change waits](../../ROADMAP.md#now-ready-for-a-real-cluster) |
| [A hold stops Tenir, not the work](../security-model.md#availability) | Scheduled runs go on while the charter is held. | |

## Not proven yet

| What | On the roadmap |
| --- | --- |
| [Tenir has run on one or two nodes](../security-model.md#not-yet-proven): an arm64 node of kind, an amd64 node of GKE, and two amd64 nodes of GKE; not on more nodes, or on a production cluster, and no sandbox has resumed on another node. | [A first production-like cluster](../../ROADMAP.md#next) |
| [The keeper inside the cluster](../security-model.md#not-yet-proven), as `tenir install` deploys it, has built a platform and kept a task on kind and on GKE, and on GKE, with `tenir onboard`'s agent part, an agent, with a build of `main` and with the release's candidate build of 0.9.0. No other Kubernetes has been tried. The end-to-end scenarios run the keeper in the suite's own process. | |
| [Snapshots through the charter's new settings](../security-model.md#not-yet-proven): two stores have been tried through them on a cluster: Cloud Storage's S3 interface, which refused the uploads ([#184](https://github.com/tenir-dev/tenir/issues/184)), and RustFS in the cluster over plain HTTP, which took the snapshots of the agents' two runs on 2026-12-19. No store outside the cluster, or over TLS, has taken a snapshot. | |
| [The engine has run against a stand-in model](../security-model.md#not-yet-proven), not against real models. | [Evaluation of the engine's drafts against real models](../../ROADMAP.md#later) |
| [An agent on a managed cluster](../guides/gke.md#agents-on-gke): two runs, each on one GKE node, on 2026-12-19: a build of `main`, then the release's candidate build of 0.9.0. Not shown: a session resumed on another node, a store outside the cluster or over TLS, Cloud Storage as the store, the 8-second promise under load or with a large image, callers outside the cluster, a second team's agent. | |
| [A run over its memory limit, on some hosts](../security-model.md#not-yet-proven), reads as a plain failure when the kernel kills the sandbox itself, as on kind in Rancher Desktop. | |
| [Upgrades on a cluster](../guides/upgrading.md#an-upgrade-on-gke): one has run, on one GKE node. Tenir moved itself, then Agent Substrate and its workers from v1.0.0 to v1.0.1, a patch release. No upgrade that migrates a database (a minor release) has run on a cluster, nor any undo or restore ([#193](https://github.com/tenir-dev/tenir/issues/193)). A new keeper that does not start is tested against a local Git host only. | [Tenir moving itself](../../ROADMAP.md#now-ready-for-a-real-cluster) |

## Technical debts

What the packs and the keeper do not do yet is listed with the [pack format](../reference/packs.md#what-tenir-does-not-do-yet): no restore of a backup, no resize of the worker pool after it is installed, no copies of the packs' images by the keeper, and no packs from outside a release.

One more:

- The keeper looks for a release's images in the registry before an upgrade, but not before the first build: there, the step `images` of `tenir onboard` checks that a mirror the charter names holds them before it installs, and the person copies them in. See [upgrading](../guides/upgrading.md#before-an-upgrade-copy-the-images).
