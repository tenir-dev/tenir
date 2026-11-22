# 0007. Durable truth is in Git, and the keeper has no database

This record explains why everything Tenir knows lives in the record repository and the cluster, and why the keeper keeps no state of its own. It is for operators who back up or rebuild a platform, and for contributors who add state to the keeper.

- **Status:** Accepted
- **Date:** 2026-11-18

## Context

A platform that people may have to rebuild by hand, after an outage or without Tenir, must not depend on state that only Tenir holds. A keeper with a database would be one more thing to back up and restore, and a second account of the truth that could disagree with Git and with the cluster.

## Decision

The record repository and the cluster are the only durable state. The keeper keeps no database. Whatever it holds in memory, or in its working copy of the record on an `emptyDir` volume, it can rebuild from them, and it reads them again on every tick (every 30 seconds by default).

So every fact Tenir needs later is written into the record, as a commit:

- the charter, the workloads and their scenarios;
- `platform/<cluster>/platform.yaml`, with each component's version and parameters, and the state of a change under way: its phase, its step, the commit it began from, whether the schedules are paused, and the wrapped images it is switching to;
- the changelog, with every step's checks and their evidence;
- the decisions, with their answers;
- the generated tree that the GitOps engine applies, and `platform/<cluster>/REBUILD.md`, the commands that rebuild the platform on an empty cluster with `kubectl` alone.

## Consequences

### Good

- A keeper that restarts, or is installed again, reads where each change stands from `platform.yaml` and the changelog. Nothing it needs was only in the old keeper's memory, which is also how a keeper on a new release continues the change that upgrades Tenir itself.
- Backing up Tenir is backing up a Git repository.
- The record is readable and reviewable: every state change is a commit with a reason.
- A cluster can be rebuilt from `REBUILD.md` without Tenir. The suite's `rebuild-from-record` scenario runs those commands on an empty cluster and checks that the rebuilt platform passes the canary task and a run started by hand.

### Bad

- Every state change is a pull request and a commit, so the record's history grows with each step, and the keeper's reaction time is bounded by its tick and the Git host.
- Some state is not in Git. Run history lives in the cluster as Jobs, kept for a week at most ([0004](0004-a-run-does-not-need-tenir.md)), and a task's own state lives in AX. Credentials are Secrets that ops create, and `REBUILD.md` names them without holding them.
- The record's layout and its schemas under `schemas/` are an interface that every release must keep reading. They are versioned `v1alpha1` today. The [record reference](../reference/record.md) describes every file.

## Alternatives considered

- **Keep the keeper's state in a database.** Faster reads and richer queries, and a second source of truth to back up and keep in step with Git.
