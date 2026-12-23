# 8. Cross-cutting concepts

This page describes the ideas that hold across all of Tenir's parts: the record as the only state, the life of a change, a workload's states, security, the engine, rendering, and how Tenir is tested. It is for contributors who change any part, and for reviewers who want to know what every part can rely on.

## The record is the only state

Everything Tenir knows lives in the record repository and in the cluster ([decision record 0007](../adr/0007-truth-in-git-no-database.md)). The keeper keeps no database. It reads the record again on every tick, from a working copy on an `emptyDir` volume, so a keeper that restarts, or a new keeper on a newer release, carries on from what the record says.

- What a change has reached is in `platform/<cluster>/platform.yaml`: the component, the step under way, and the full commit the change began from.
- What each step proved is in its changelog entry, with every check and its evidence.
- What people decided is in `decisions/`, and what they accepted is in `workloads/`.
- What the cluster must run is the generated tree under `platform/<cluster>/`, which Argo CD applies and which `REBUILD.md` can rebuild without Tenir.

Some state is not in Git: a run's result lives on its Job for at most a week, a task's own state lives in AX, and credentials are Secrets that ops create. [Concepts](../concepts.md#the-record-repository) lists the record's files, and the [record reference](../reference/record.md) every field.

## Changes, steps and their undo

A [change](../concepts.md#changes) is anything Tenir does to the platform, carried by one or more pull requests in its own name. A component's install, upgrade or removal is a change made of steps, one pull request each, taken in the order its pack gives. Each step has a class, which the charter's `authority` turns into alone, ask or never, and an undo kind, `revert`, `restore` or `none`.

```mermaid
stateDiagram-v2
  accTitle: The life of a change's step
  accDescr: The keeper opens a step's pull request. While tenir/verify has not passed, the step is waiting, and a person may close it, which declines it, and reopen it, which takes that back. Once tenir/verify passes, the keeper merges it, and the step is applying until Argo CD's application tenir-system is synced and healthy; if that takes more than 30 minutes from when the pull request merged, the step fails. The keeper then checks the step: if every check passes, it opens the next step, or closes the change, in the next change's first pull request or in one of its own; if a check fails, the step fails. A failed step that undoes by revert is undone. One that undoes by restore or none is held back until ops answer the decision, when the keeper checks it again.
  state "held back" as heldBack
  [*] --> opened: the keeper opens the step's pull request
  opened --> waiting: tenir/verify has not passed
  opened --> merged: tenir/verify passed
  waiting --> merged: tenir/verify passed
  waiting --> declined: a person closes it without merging
  declined --> waiting: a person reopens it
  merged --> applying
  applying --> checking: tenir-system synced and healthy
  applying --> failed: not synced 30 minutes after the pull request merged
  checking --> passed: every check passed
  checking --> failed: a check failed
  passed --> [*]: the next step, or done
  failed --> undone: the step undoes by revert
  failed --> heldBack: the step undoes by restore or none
  heldBack --> checking: ops answer the decision
  undone --> [*]
  declined --> [*]
```

The names are the statuses the keeper reports for its last tick, and the results a step and a change record in the changelog: a step passed, failed or was declined, and a change ends `done`, `undone` or `declined`. A check whose answer cannot be read is unknown, not failed, and keeps the step in `checking` until a later tick reads it. Closing the pull request of a change's first step declines the whole change, which Tenir records and does not open again. Closing a later step's pull request leaves the change where it was, and the keeper reports it declined on every tick until someone reopens it. A first step's decline is in the record: to take it back, ops remove its changelog entry from `main` in a pull request, then reopen the step's. The gate allows that removal for a declined entry only, by ops, and refuses every other removal of an entry or a decision except a `leave`, which the crew that owns the decision removes the same way. Any other closed pull request of Tenir's goes on once it is reopened. A close counts for the history it was made in: once `main` no longer holds the commit the pull request was made on, the keeper may open the change again. The keeper closes a first step's pull request itself when a person moved `main` past it and the record no longer leads to the change, such as a removal of AX once a task workload is accepted again. It says why on the pull request, and that is no decline: the change opens again when the record leads to it again. [6. Runtime view](06-runtime-view.md#how-a-failed-step-is-undone) says what each undo kind does to `platform.yaml`.

## A workload's states

Every workload is in one of five [states](../concepts.md#workload-states), which `tenir status` shows with the reason. The keeper works the state out on every tick from the record and the cluster; it is stored nowhere.

```mermaid
stateDiagram-v2
  accTitle: A workload's states
  accDescr: A workload is proposed while a pull request brings its file, or while its file misses something it needs to be accepted. Accepted without scenarios, it becomes a draft; accepted with scenarios, it is unmet until it is placed as accepted, its last proof passed, no decision about it is open and its last run kept its promise, and then it is kept. A new version, a failed proof, an open decision or a broken promise makes a kept workload unmet again. A draft that gains scenarios and a pass rule becomes unmet. A workload whose file is gone, or a draft whose period ended, is retired.
  [*] --> proposed: a pull request brings its file
  proposed --> draft: accepted, no scenarios
  proposed --> unmet: accepted, with scenarios
  draft --> unmet: scenarios added
  unmet --> kept: every condition holds
  kept --> unmet: a condition breaks
  draft --> retired: period over, or file deleted
  unmet --> retired: file deleted
  kept --> retired: file deleted
  retired --> [*]
```

A workload is kept when every condition holds: it is placed as accepted, its last proof passed, no decision about it is open, and its last run broke no promise. A new version, a failed proof, an open decision or a broken promise makes it unmet again. A draft never becomes unmet through a run: only a kept workload's runs and decisions can make it unmet. A workload stays retired while a changelog entry of the cluster names it.

## Security

The [security model](../security-model.md) is the one place that says who may do what and what is not protected. In short:

- **The keeper cannot widen its own authority.** It writes only in `tenir-system` and creates run Jobs in the runs namespaces. Every other change is a pull request that the gate judges, in the record's CI, with the base's charter, and posts under an identity the keeper does not hold ([the idea](../security-model.md#the-idea), [identities](../security-model.md#identities)).
- **The gate binds on every account.** The keeper judges each commit on `main` and pins Argo CD to the last one that passed. A ruleset, a protected environment and read-only workflow tokens add GitHub's enforcement where the plan allows them ([what GitHub must enforce](../security-model.md#what-github-must-enforce)).
- **Kubernetes holds the rest.** Roles, Pod Security, quotas, network policies and Agent Substrate's egress gateway carry the limits whatever Tenir's code does ([what runs where](../security-model.md#what-runs-where-and-with-what-rights)).
- **No secret is in the record**, and the keeper reads no Secret but those the charter names for the crews' webhooks and for the models' files. Text passes through the secret filter before it reaches an engine job, `/status`, a card or a notification ([secrets](../security-model.md#secrets)).
- **A workload reaches only what its reach names**, by host name, and never holds a credential: the gateway adds it outside the sandbox ([reach](../security-model.md#reach)).
- **Ops can stop Tenir** with one pull request, `tenir hold`, once they merge it, and scheduled runs go on ([hold](../security-model.md#hold)).

What this does not protect against is listed in the security model, and summed up in [11. Risks and technical debts](11-risks-and-technical-debts.md).

## The engine

A language model only drafts, explains and words; code decides and applies ([decision record 0001](../adr/0001-code-decides-the-model-drafts.md)). The engine has four jobs, each a fixed type: draft a workload, explain a failure, word a decision, and propose a local patch.

- Code collects each job's evidence, passes every string through the secret filter, and cuts it to 24 KiB.
- The engine runs as its own Job, in `tenir-system`, with a service account that mounts no token. It reaches only the keeper's engine port, DNS and HTTPS on public addresses, plus any private ranges ops name.
- A job has at most 8 turns, 20 000 tokens in one answer and two minutes, and its answer is corrected at most three times before it fails.
- Its answer is parsed as the job's type and refused when a field is unknown, missing, empty or too long, or names an option or a file its input did not hold.
- Nothing it returns is applied directly. A draft is shown on the owner's pull request, an explanation and a wording go to people, and a patch becomes a pull request for ops.

The keeper runs the engine only when started with `--engine-model-secret`, which no manifest Tenir ships sets, and every place that uses a job has a path without one.

## Rendering

The generated tree under `platform/<cluster>/` is rendered in one place, `tenir-packs`, and the keeper, the gate and `tenir render` all use it. The same record and the same packs always give the same bytes, so the gate can judge a generated file by rendering it again. A release renders only the versions it pins ([decision record 0005](../adr/0005-one-release-one-set-of-pins.md)). The renderer orders objects for Argo CD with sync waves, so that a sync on an empty cluster applies the steps in order, and has Argo CD create a Job again when its manifest changes. A local patch, which always needs ops, changes one generated object where no parameter covers it. The [pack reference](../reference/packs.md#what-the-renderer-writes) says exactly what the renderer writes.

## Adapters

Each outside system is reached through one crate: AX through `tenir-ax`, Agent Substrate through `tenir-substrate`, the GitOps engine through `tenir-cluster`, and the Git host through `tenir-githost` ([decision record 0006](../adr/0006-outside-systems-through-adapters.md)). How to install, check, upgrade and remove a component lives in its pack, which is data, not in the adapter.

## Testing

Tenir is tested in three layers, which [testing](../contributing/testing.md) describes:

- **Tests that need nothing but Rust**, run on every pull request. They use snapshots for anything a person reads or a cluster applies, a local Git host and mock HTTP servers in place of GitHub, registries and the model, and fixtures with invented identities.
- **The gate's cases**, under `fixtures/gate/`: each is a pull request with the verdict `tenir verify` must reach.
- **The end-to-end suite**, under `suite/`, which runs the keeper against a real kind cluster through pull requests on a local Git server.

No result may depend on the day a test runs: tests read a fixed clock, and a scheduled job runs every test binary with its clock a year ahead.
