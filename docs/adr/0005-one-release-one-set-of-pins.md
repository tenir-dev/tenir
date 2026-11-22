# 0005. One Tenir release carries one set of pins

This record explains why the versions of the components Tenir installs are fixed by the Tenir release, and what that means for upgrades and undo. It is for operators planning upgrades and for contributors changing a pack.

- **Status:** Accepted
- **Date:** 2026-11-18

## Context

The components Tenir installs move together. AX's task runner must match its server; AX works with Agent Substrate `v1.0.x`; the worker image must match the node agent. A combination nobody ran together is a combination nobody knows to work, and a platform that teams depend on should only ever run proven ones.

## Decision

Packs ship inside the Tenir release: the binary carries every pack's `pack.yaml`, templates and upstream files, and the packs of one release are tested together before it. Each pack pins exactly one version of its component, a release tag or a commit, with its images by digest.

Moving a cluster to newer components means moving it to a newer Tenir release. A release renders only the versions it pins.

A charter can hold a component back with a pin (`tenir pin`). A pin stops the move: the component stays where it is, and the keeper's status says which pin holds it and why. It does not make a release render a version it does not carry.

## Consequences

### Good

- Every combination that runs on a cluster is one that was tested together.
- The gate can judge a generated file by rendering it again, because the release knows exactly one version of each component ([0003](0003-the-repository-ci-is-the-gate.md)).
- The pack format needs no version of its own and no compatibility matrix. It changes with a release, and the release notes say how.
- Tenir loads no pack from outside its release. A component whose pack the release does not carry cannot be rendered, and any change to it goes to ops with no undo.

### Bad

- **An upgrade's undo cannot render the old version.** So an upgrade is undone by bringing back the record as it was committed where the upgrade began. For AX, whose upgrade steps are all undone by a revert, a failed step takes every file under `platform/<cluster>/` back to that commit, and the gate accepts the revert by comparing it with that commit, byte for byte.
- **Files move at their step.** During an upgrade, a file that a later step renders stays as it was committed until that step, and the gate holds the pull request to those bytes. The pack's step order decides when each file moves.
- **Some undo is a restore.** Agent Substrate's upgrade steps need a backup to undo. Tenir takes a database backup before the API server moves on a new minor release, but it does not carry out a restore itself: a failed step goes to ops.
- **Newer components wait for a release.** Operators cannot take a newer AX commit or Agent Substrate release on their own; they move Tenir.
- **Tenir moving itself takes two releases.** The release that runs renders the first step, which changes only the keeper's image; the new release continues from the changelog entry and renders the rest of its own pack. This is built and tested against fakes. It has not yet run on a cluster.
- **Upstream has not moved yet.** The suite's `upgrade` scenario moves AX from the commit the previous Tenir release pinned. Agent Substrate has no release after `v1.0.0`, so the `substrate-upgrade` scenario runs every upgrade step on a record that claims an older version, and no version really changes.

[Upgrading](../guides/upgrading.md) describes an upgrade as operators see it, and the [pack format](../reference/packs.md) describes the steps.

## Alternatives considered

- **Let each component float on its own.** Newer parts sooner, and combinations of versions that nobody proved together.
