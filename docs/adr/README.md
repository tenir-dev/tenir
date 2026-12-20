# Decision records

This folder holds Tenir's architecture decision records: the choices that shape the whole project, why they were made, and what they cost. Read them to understand why Tenir works the way it does before you propose to change it.

## What a decision record is here

A decision record (ADR) is a short page about one decision that is hard to reverse or that many parts of Tenir rely on, such as who may write to a cluster or where state lives. Smaller choices belong in code comments, pull requests and the reference pages.

Each record has the same parts:

| Part | What it says |
| --- | --- |
| Status | `Proposed`, `Accepted`, `Superseded by NNNN` or `Rejected`. An accepted record that was changed later says `Accepted, amended on <date>`. |
| Date | The day the decision was accepted. |
| Context | The problem and the forces at play, in terms a newcomer can follow. |
| Decision | What Tenir does, as it stands today. |
| Consequences | What follows, good and bad, including the limits that are still open. |
| Alternatives considered | What else was weighed, and why it lost. |

A record describes the decision as the code holds it. When the code changes what a decision means, the record is amended in the same pull request: the decision and its consequences are rewritten to match, and the status line gains the date. When a decision is replaced, a new record says so and the old one's status points to it. Records are never deleted.

## Proposing a decision

1. **Open an issue first** that describes the problem, so that it can be discussed before anyone writes the record.
2. **Add a record** in a pull request: copy the shape of an existing one into `docs/adr/NNNN-short-title.md`, with the next free number, a title that states the decision, and `Status: Proposed`.
3. **Discuss it in the pull request.** Anyone may comment. The pull request also carries, or links, the code and documentation changes the decision needs.
4. **Accept it.** When the maintainers accept it, the status becomes `Accepted` with the date, the record joins the index below, and the pull request merges. A record that is not accepted is closed, or merged as `Rejected` when the reasons are worth keeping.

[MAINTAINERS.md](../../MAINTAINERS.md) says who decides, and [CONTRIBUTING.md](../../CONTRIBUTING.md) how to open a pull request.

## Index

| Record | Decision | Status |
| --- | --- | --- |
| [0001](0001-code-decides-the-model-drafts.md) | Code decides and applies; the model drafts, explains and authors. | Accepted |
| [0002](0002-no-cluster-wide-write.md) | Tenir never holds cluster-wide write access. | Accepted |
| [0003](0003-the-repository-ci-is-the-gate.md) | The repository's CI is the gate. | Accepted, amended on 2026-11-21, 2026-11-28 and 2026-12-01 |
| [0004](0004-a-run-does-not-need-tenir.md) | A run does not need Tenir. | Accepted |
| [0005](0005-one-release-one-set-of-pins.md) | One Tenir release carries one set of pins. | Accepted |
| [0006](0006-outside-systems-through-adapters.md) | Outside systems are touched through adapters. | Accepted |
| [0007](0007-truth-in-git-no-database.md) | Durable truth is in Git, and the keeper has no database. | Accepted |
| [0015](0015-the-user-picks-the-storage-and-the-registry.md) | The user picks the storage and the registry, and Tenir uses them as given. | Accepted |

The [architecture](../architecture.md) shows how these fit together, and the [security model](../security-model.md) lists what they hold and what they do not.
