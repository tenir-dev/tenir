# 6. Runtime view

This page shows Tenir at work: how a change travels from a need to a merged, applied, checked and recorded state, how a failed step is undone, and what the keeper does on each tick. It is for contributors changing the keeper, and for operators who want to know what Tenir will do on their cluster.

## How a change flows

Every change follows the same path: a pull request, the gate, a merge, an apply, checks, and a changelog entry. Three cases show it.

### A platform need

The first accepted workload needs Agent Substrate, a worker pool and AX, and Argo CD unless the charter's `mustReuse` names the GitOps engine already there. The keeper also carries Tenir itself as a component. The keeper's planner compares what the charter and the accepted workloads need with `platform.yaml`, and plans each missing component as a change: its pack's steps, in order.

1. The keeper opens the first step as a pull request in its own name. It changes `platform.yaml` (the component and the step under way), the generated files the step renders, and the change's changelog entry.
2. The gate judges it. A step whose class the charter gives `alone` passes; one whose class is `ask` waits for ops to approve; one whose class is `never` is refused; one whose undo kind is `none` always waits for ops.
3. Once `tenir/verify` has passed, the keeper merges it.
4. Argo CD applies the merged revision. The keeper waits until Argo CD's application `tenir-system` is synced and healthy at the head of `main`, for at most 30 minutes from when the step's pull request opened.
5. The keeper runs the step's checks and any action the step names, such as waiting for runs to end or wrapping images again, and records each check with its evidence in the changelog entry.
6. If every check passed, the keeper opens the next step, or the pull request that closes the change with the outcome `done`. If one failed, it undoes the step (below).

A fresh platform is built this way, component by component in the order their packs need: Argo CD when there is none, in two steps (Argo CD, then Tenir's projects and applications); then Agent Substrate in three steps (the installer's account, the install through upstream's installer, and Agent Substrate's access policy); Tenir itself, in one step that puts the keeper's own objects into the record; the worker pool; and AX in two steps (its database, then its server, whose checks include a canary task that runs a command in a sandbox).

### A declaration

1. A team member runs `tenir declare`, which opens a pull request in their name with a minimal workload file.
2. The keeper picks it up. It checks that the author is on the team, comments with a mark so that it picks the declaration up once, and starts a wrap Job in `tenir-system`. The wrap Job inspects the image, appends AX's runner and pushes the result to the charter's registry.
3. The keeper starts the trial: the run driver, in `tenir-system`, runs the wrapped image once under the charter's draft allocation, with the hosts the declaration names and no credential.
4. The keeper completes the workload file from the trial and the image's labels, pushes it onto the declaration's pull request, and posts the card. With a model key, an engine job words it.
5. The person reads it, edits it if they like, and runs `tenir accept`. The gate checks that they are on the team and that the workload fits the charter; what goes beyond the team's share or reach waits for ops. The pull request merges.
6. The keeper places the workload: a change of its own that wraps the image again (the same digest as the trial's) and adds the workload to `platform.yaml` with everything that renders from it. The gate checks that what is placed is what was accepted, that the wrapped image is the original plus exactly the runner layer, and that every generated file is what its sources render to. A new team's first placement waits for ops, unless the charter says `team: alone`.
7. After the merge, Argo CD applies the team's namespace, quota and accounts under `system/`, and the workload's task template and CronJob under `apps/`. The keeper creates the workload's gateway and workspace in AX from `ax/`.
8. Once both applications are synced and healthy, the keeper proves the workload: it runs each scenario the stated number of times. It records the result in a changelog entry of its own, which it merges alone. If the scenarios pass at the required rate, the workload is kept.

### A run

1. The workload's CronJob in `tenir-runs-<team>` starts a Job on schedule, or the keeper creates one from the CronJob when someone runs `tenir run`.
2. The run driver reads the task template from its ConfigMap and asks AX for a task under a name of its own. AX creates the task as an Agent Substrate actor in the team's atespace, with the workload's gateway, and the run driver resumes it.
3. Agent Substrate places the actor on a worker of the pool and starts the wrapped image in a gVisor sandbox. AX's runner runs the image's command.
4. The run driver follows the worker pool's log for the task's lines, up to the runner's exit record. It then deletes the task, waits for the actor's last usage record, and writes the result onto its own Job. The Job's deadline is the workload's `finishWithin`, plus two minutes for this.
5. On its next tick, the keeper reads the result and checks the run. A run that broke its promise leads to a repair or a decision, and the team's webhook hears about it.

## How a failed step is undone

A step fails when one of its checks fails, or when Argo CD has not reported it synced and healthy within 30 minutes of when its pull request opened. The keeper then records the failed checks with their evidence and acts by the step's undo kind.

| Undo kind | What the keeper does |
| --- | --- |
| `revert` | In an install, it takes the component out of `platform.yaml`. In a removal, it would leave the component as it was; no removal step in this release's packs undoes by revert. In an upgrade whose steps all undo by revert, such as AX's, it brings the whole cluster tree back, file by file, to how it was committed at the commit the change began from. The gate accepts that revert only because the tree equals that commit's byte for byte, since a release renders only its own versions. In Tenir's own move, whose first step the running release renders, it puts the `tenir` component back as it was where the move began. A revert step in any other upgrade changes nothing in `platform.yaml`. |
| `restore` | The release cannot render a restore, so the change stays where it is. |
| `none` | Nothing can be undone, so the change stays where it is. |

In both cases the keeper opens one decision for ops in the same pull request, with two options: try the step again, or leave the component out (or keep it at its version, or keep it installed). With a model key, an engine job may also propose a local patch, as a pull request for ops that Tenir never merges itself; it does not when a whole upgrade was reverted. Until ops answer, a change that stays where it is holds back the whole platform: the keeper still proves workloads and makes the repairs that touch no platform file, and nothing else. After a revert, the keeper plans nothing more for that component, and goes on with the others.

A failing workload is handled the same way, inside the charter's authority. The keeper first finds where the failure started: its own last change, the platform, the workload, its reach, or something outside such as the model provider. Then it repairs what it may: it reverts its own last change when that change undoes by revert, in a pull request the gate judges as a `platform-upgrade`; it raises the workload's memory limit inside the team's allocation when a run ended near it and the charter lets Tenir resize alone; or it runs the workload again, twice at most since its last good run. Each repair is a changelog entry, and each run is repaired once. What it may not repair alone becomes one decision for the crew that owns it.

**When Tenir moves itself** to a newer release, the first step, rendered by the release that runs, changes only the keeper's image. The keeper's Deployment rolls with one pod more and none fewer, so the old keeper stays up, holding the lease, until the new one is ready. The new keeper continues the change from its changelog entry and renders the rest of its own pack. If the new image never becomes ready, the step fails its checks after its time to apply, and the old keeper reverts it.

## How the keeper decides what to do

The keeper ticks every 30 seconds. One keeper acts at a time: it holds a Lease in `tenir-system`. The Deployment has one replica, so a second keeper exists only while a new one rolls out, and it waits on standby until the lease is free. Each tick takes one look at the record and at most one step, in this order:

1. Read the record at the head of the default branch. If a file in it is invalid, stop until it is fixed.
2. Observe: work out each workload's state, check the latest runs, find where each failure started, and tell a team when a workload's last run broke a promise for a reason it has not been told of.
3. If the record has no charter for this cluster, stop. If the charter is held, stop.
4. If a generated file on the default branch differs from what its sources render to, open a decision for ops: adopt the edit as a local patch, or put the file back.
5. Bring AX's gateways and workspaces to what `ax/` holds, and delete the tasks that killed runs left behind.
6. Pick up new declarations, and move each trial and draft one step.
7. If one of Tenir's pull requests on `platform.yaml` is open, merge it when the gate has passed, and otherwise wait. The tick ends there either way.
8. If a component's change is under way, move it on by one step, unless a decision holds it back. While a decision holds it back, the keeper still proves workloads and makes the repairs and decisions that touch no platform file.
9. Otherwise, start the next planned change of a component, unless a decision, a declined pull request or ops' answer holds it back.
10. With nothing to plan: move Tenir to a newer release if one exists, place accepted workloads, prove placed workloads that have no proof, switch to a proven new version, pause or resume workloads by their decisions, repair, and retire drafts whose time is up.

The keeper has no state of its own. Which step is under way is in `platform.yaml`, what each step proved is in its changelog entry, and the open pull requests are on GitHub, so a keeper that restarts picks up where the last one stopped. A tick has two hours at most. Calls to GitHub, AX, registries and webhooks have time limits of their own; reads of the Kubernetes API have none, and `git` stops only when a transfer stalls. `/healthz` answers 503 once no tick has ended for two hours and two tick intervals.
