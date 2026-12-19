# 1. Introduction and goals

This page says what Tenir does, for whom, which qualities matter most, and what is not built yet. It is for anyone meeting Tenir's architecture for the first time.

## What Tenir does

Tenir keeps an AI platform working on a Kubernetes cluster, for the agents that a cluster's teams bring. A team points Tenir at a container image that holds an agent. Tenir drafts what it will keep true about the agent, builds the platform the agent needs, runs it, and checks every run. Every change Tenir makes is a pull request to a Git repository, the record, and a check in that repository's CI, the gate, judges each one against the rules that ops wrote in the charter. [Concepts](../concepts.md) explains each of these words.

| What Tenir does | Where it is described |
| --- | --- |
| Reads what a cluster offers, and writes a record's starting files | [`tenir preflight`](../reference/cli.md#tenir-preflight), [`tenir init`](../reference/cli.md#tenir-init) |
| Turns a declared image into a drafted workload: wraps it, tries it once in a sandbox, and drafts its file and card | [A declaration](06-runtime-view.md#a-declaration-until-the-card) |
| Builds the platform the accepted workloads need, in one pull request on an empty cluster, each step checked and recorded | [The first build](06-runtime-view.md#the-first-build) |
| Places and proves a workload, checks every run, repairs what the charter lets it repair, and asks the crew that owns the rest | [Acceptance](06-runtime-view.md#acceptance-until-the-workload-is-kept), [a run](06-runtime-view.md#a-run), [repairs](06-runtime-view.md#how-a-failing-workload-is-repaired) |
| Moves the platform, and itself, to newer releases, and undoes a step that fails | [Upgrading](../guides/upgrading.md), [a failed step](06-runtime-view.md#how-a-failed-step-is-undone) |
| Stops when ops hold it, and keeps a component where a pin says | [Hold, pin and release](../concepts.md#hold-pin-and-release) |

## Quality goals

These are the qualities Tenir's architecture must keep, most important first. Each one comes from a decision record, which says why it was chosen and what it costs. [10. Quality requirements](10-quality-requirements.md) makes each one concrete, with the test that shows it.

| | Goal | What it means | Decision record |
| --- | --- | --- | --- |
| 1 | **Bounded authority** | The charter's limits hold even when the keeper is wrong or taken over. The keeper writes only in its own namespaces, and every other change is a pull request that a gate outside the keeper judges. | [0002](../adr/0002-no-cluster-wide-write.md), [0003](../adr/0003-the-repository-ci-is-the-gate.md) |
| 2 | **The model only drafts** | A model's output never changes the cluster or the record. Code decides, validates what the model returns, and works with no model at all. | [0001](../adr/0001-code-decides-the-model-drafts.md) |
| 3 | **The work outlives Tenir** | Scheduled runs go on when the keeper is down, being upgraded or removed. | [0004](../adr/0004-a-run-does-not-need-tenir.md) |
| 4 | **Rebuildable and reviewable from Git** | The record is the only durable state. Every change is a commit with its evidence, and the record alone rebuilds the platform. | [0007](../adr/0007-truth-in-git-no-database.md) |
| 5 | **Only tested combinations run** | One release pins every component, tested together, and an upgrade is undone by going back to the commit it began from. | [0005](../adr/0005-one-release-one-set-of-pins.md) |

## Stakeholders

| Who | What they want from Tenir's architecture | Where to start |
| --- | --- | --- |
| **Ops**: platform, DevOps and SRE engineers who own the cluster | What Tenir installs, what it may change alone, what it holds, and how to stop it | [3. Context and scope](03-context-and-scope.md), [7. Deployment view](07-deployment-view.md), the [security model](../security-model.md) |
| **The AI crew**: the teams who bring workloads | What Tenir keeps true about a workload, what the workload may reach, and what happens when it fails | [Concepts](../concepts.md), [6. Runtime view](06-runtime-view.md) |
| **Contributors** | Where each piece of code lives, how the parts talk, and what every part can rely on | [5. Building block view](05-building-block-view.md), [6. Runtime view](06-runtime-view.md), [8. Cross-cutting concepts](08-cross-cutting-concepts.md) |
| **Security reviewers** | The trust boundaries, the identities, and what Tenir does not protect against | The [security model](../security-model.md), [11. Risks and technical debts](11-risks-and-technical-debts.md) |

## What is not built yet

- Taking a placed agent off the platform when it is retired, a canary agent, and callers outside the cluster. Agents that serve requests and stay reachable are built, as [your first agent](../guides/first-agent.md) shows; among what is left are these, and [your first agent](../guides/first-agent.md#what-is-not-built) lists more.
- A command that proposes a new version or a changed target of a workload. Today you edit the workload file in a pull request.
- Scenario runs on a schedule, and a new proof when a scenario changes.
- Git hosts other than GitHub, and GitOps engines other than Argo CD.

The [roadmap](../../ROADMAP.md) says what comes next.
