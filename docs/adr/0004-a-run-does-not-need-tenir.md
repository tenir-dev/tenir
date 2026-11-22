# 0004. A run does not need Tenir

This record explains why a workload's runs are Kubernetes Jobs that go on without the keeper, and what stops when Tenir is removed. It is for operators who need to know what happens when Tenir is down or gone.

- **Status:** Accepted
- **Date:** 2026-11-18

## Context

Teams depend on their scheduled runs: a nightly report, a triage pass every hour. Tenir keeps the platform those runs need, but it is one more process that can crash, be upgraded or be removed. If every run went through the keeper, any of those would stop the work, and removing Tenir would mean losing it.

## Decision

Schedules, deadlines and run history are Kubernetes objects that Tenir renders into the record, and that the GitOps engine applies like everything else:

- Each workload has a CronJob in its team's runs namespace, `tenir-runs-<team>`. It starts Tenir's run driver, which ships in Tenir's image and needs AX and Agent Substrate, not the keeper.
- A run's deadline is the Job's `activeDeadlineSeconds`: the workload's `finishWithin`, plus two minutes for the run driver to clean up and write the result.
- The CronJob forbids overlapping runs and skips a run it could not start within five minutes of its time. Its history is the last five successful and five failed Jobs, each kept for at most a week.
- A workload that runs only on demand has its CronJob suspended, and runs start from its template.

Removing Tenir stops the keeping, not the work.

When the keeper must stop runs, it does so through the record as well: the step of an upgrade that pauses runs, or a decision whose `whileOpen` is `pause`, renders the CronJob with `suspend: true` in a pull request like any other.

## Consequences

### Good

- Scheduled runs go on when the keeper is down, being upgraded or removed. The suite's `remove-tenir` scenario removes Tenir as `tenir install --uninstall` prints it, and checks that the next scheduled run succeeds without it.
- A run can be started by hand with `kubectl`, from the workload's CronJob, with or without Tenir.
- Pausing a schedule is a reviewed change with a reason in the record, not a side effect of the keeper's state.
- [Uninstalling](../guides/uninstalling.md) can say exactly what stays and what stops.

### Bad

- Everything else stops with the keeper: checks of runs, repairs, proofs, decisions, notifications, drafts and runs on demand with `tenir run`, which goes through the keeper.
- Run history is what Kubernetes keeps, at most five Jobs of each outcome per workload for a week, and not a durable log in Git.
- The run driver still needs AX and Agent Substrate. Removing Tenir leaves them in place, with one cluster-wide grant for Agent Substrate's installer, which ops remove by hand once nothing will install or upgrade it again.

## Alternatives considered

- **Have the keeper start every run.** Simpler bookkeeping, with one place that knows every run, but every run would stop with the keeper.
