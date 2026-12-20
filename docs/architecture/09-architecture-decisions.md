# 9. Architecture decisions

This page is the index of Tenir's decision records: what each one decides, and where its effect shows in these pages. It is for anyone who wants to know why Tenir works the way it does before proposing to change it. The records themselves are in [`docs/adr/`](../adr/README.md), which also says how to propose a new one.

| Record | Decision | Status | Where it shows |
| --- | --- | --- | --- |
| [0001](../adr/0001-code-decides-the-model-drafts.md) | Code decides and applies; the model drafts, explains and authors. | Accepted | [The engine](08-cross-cutting-concepts.md#the-engine) |
| [0002](../adr/0002-no-cluster-wide-write.md) | Tenir never holds cluster-wide write access. | Accepted | [Channels](03-context-and-scope.md#channels), [the cluster's namespaces](07-deployment-view.md#level-2-the-clusters-namespaces) |
| [0003](../adr/0003-the-repository-ci-is-the-gate.md) | The repository's CI is the gate. | Accepted, amended on 2026-11-21, 2026-11-28 and 2026-12-01 | [How the gate judges a pull request](06-runtime-view.md#how-the-gate-judges-a-pull-request) |
| [0004](../adr/0004-a-run-does-not-need-tenir.md) | A run does not need Tenir. | Accepted | [A run](06-runtime-view.md#a-run) |
| [0005](../adr/0005-one-release-one-set-of-pins.md) | One Tenir release carries one set of pins. | Accepted | [How a failed step is undone](06-runtime-view.md#how-a-failed-step-is-undone), [rendering](08-cross-cutting-concepts.md#rendering) |
| [0006](../adr/0006-outside-systems-through-adapters.md) | Outside systems are touched through adapters. | Accepted | [The crates](05-building-block-view.md#level-2-the-crates), [adapters](08-cross-cutting-concepts.md#adapters) |
| [0007](../adr/0007-truth-in-git-no-database.md) | Durable truth is in Git, and the keeper has no database. | Accepted | [The record is the only state](08-cross-cutting-concepts.md#the-record-is-the-only-state) |
| [0015](../adr/0015-the-user-picks-the-storage-and-the-registry.md) | The user picks the storage and the registry, and Tenir uses them as given. | Accepted | [What Tenir builds on](02-architecture-constraints.md#what-tenir-builds-on), [what crosses the boundary](03-context-and-scope.md#what-crosses-the-boundary) |

[4. Solution strategy](04-solution-strategy.md) says which quality goal each decision serves. A decision that the code changes is amended in the same pull request, as the [records' own rules](../adr/README.md#what-a-decision-record-is-here) say.
