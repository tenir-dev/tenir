# Upgrading Tenir and the platform

This guide explains how Tenir moves itself, and the components it keeps, to newer versions: what a release pins, how each upgrade runs as steps with checks and an undo, what ops approve along the way, and how to pin a component or hold the whole cluster. It is for ops.

## In short

- A Tenir release carries one set of pins: the version of every component it can install, and the digest of every image. The packs that hold them are built into the `tenir` binary and the keeper's image.
- To get newer components, a cluster moves to a newer Tenir release. The keeper finds the new release, moves itself to it, and the new keeper then moves each component to the version it pins.
- Where the charter names a mirror, ops copy the new release's images into it first, with `tenir copy-images` or their own tool. The keeper starts no move of a component until the mirror holds every image its plan pins.
- Every move is a series of pull requests to the record, one per step. Each step is applied by Argo CD, checked, and recorded with its evidence in the changelog before the next one opens. A step that fails its checks is undone where its pack says a revert undoes it, and goes to ops as a decision.
- With the charter that `tenir init` writes, ops approve every upgrade step.
- `tenir pin` keeps a component where it is. `tenir hold` stops every change Tenir makes, once you merge its pull request.

## What a release pins

Each pack under `packs/` names the version it installs in `pin`. Tenir 0.9.0 pins:

| Component | Pack | Pinned at | Needs |
| --- | --- | --- | --- |
| Tenir itself | `tenir` | release `v0.9.0` | |
| Argo CD, when the cluster has no GitOps engine | `argo-cd` | release `v3.6.1` | |
| Agent Substrate | `agent-substrate` | release `v1.0.1` | |
| The door, for agents | `door` | release `v1.0.1` | Agent Substrate `v1.0.x` |
| The worker pool, `tenir-workers` | `worker-pool` | release `v1.0.1` | Agent Substrate `v1.0.x` |
| AX | `ax` | commit `28c414720e32` | Agent Substrate `v1.0.x` |

The keeper knows only the pins of the release it runs, and moves a component only to the version its release pins. The record's `platform/<cluster>/platform.yaml` says which version each component is at, which Tenir release the record follows (`release`), and any change under way.

## Before an upgrade: copy the images

Without a mirror, the cluster pulls each image from where the release publishes it, and there is nothing to copy. Where the charter names one, in `registry.mirror` or the older `mustReuse.registry`, the cluster pulls every image from there, by digest. The keeper copies no image, so copy them first, with the new release's `tenir` or any tool that copies by digest:

```bash
tenir copy-images --to <mirror> --registry-config <push file>
```

It reads Tenir's own images from `ghcr.io/tenir-dev` with no sign-in. On a machine that cannot reach `ghcr.io`, add `--from-layouts` with the images as files, as [the reference](../reference/cli.md#tenir-copy-images) says.

`tenir copy-images` copies the images the packs pin first, and Tenir's own image last, tagged with the release's version. When the keeper's image comes from your mirror, that tag is what the keeper looks for. So the keeper finds the new release only once the other images are in. The last lines of `tenir copy-images` say how it went. On GKE, with 21 images:

```text
21 images: 11 copied, 10 there already, 0 failed.
```

It took 131 seconds there.

The keeper checks too. Before the first pull request of a component's move, it looks in your mirror for every image the plan pins, with the read credentials it reads the registry with already. While one is missing, or the registry does not answer for one, the keeper opens nothing. `tenir status` then says `waiting:`, names the missing images, and gives the `tenir copy-images` command that copies them. Once they are all there, the move starts on the next tick.

Tenir's own move does not wait: the keeper found the new release's image in your mirror, and the `tenir` pack pins no other. If the copy failed part of the way, Tenir may still move itself; the next component's move then waits for its images. The first build is not held this way: copy the images before you onboard. `tenir onboard` copies none, and checks a mirror only where it can read it as anyone.

## How Tenir moves itself

The keeper carries Tenir as one more component, `tenir`. From the first platform build on, `platform.yaml` lists it beside the others, and the keeper's own Deployment is one more file under `platform/<cluster>/system/tenir/`.

### When it moves

The keeper looks for a newer release only when it has nothing else to do: no change of its own open, no component to install or move, no change under way. It then lists the tags of the registry repository its own image comes from, `ghcr.io/tenir-dev/tenir` for a released image. A tag counts as a release when it is a version of the form `0.5.0`; the keeper takes the newest one newer than its own release, with the image that tag points at, pinned by digest.

It does not move when:

- the charter has any pin for `tenir`, whatever version or end date the pin names;
- a decision about `tenir` is open, such as one about a move that failed;
- ops declined the same move before, by closing its first pull request without merging it;
- it cannot list the tags. The keeper logs why and tries again on a later tick.

`tenir keeper --releases` names another repository to look in, and `--releases-auth` a Docker configuration file whose credential lists a private repository's tags. The Deployment that `tenir install` prints and the record renders sets neither, so a keeper looks where its own image comes from.

### The two steps

A release can render only its own templates, so Tenir moves itself in two steps, each one a pull request:

1. **`image`**, rendered by the release that runs now. It changes only the keeper's image, in `platform/<cluster>/system/tenir/keeper.yaml`. Once it merges, Argo CD rolls the keeper's Deployment with one pod more and none fewer: the running keeper stays up until the new one is ready, and the lease `tenir-keeper` lets only one of them act. The step's check is that the Deployment `tenir-keeper` is ready. Once it passes, the old keeper leaves the rest to the new one: the next step is the new release's to render.
2. **`keeper`**, rendered by the new release. The new keeper reads where the move stands from its changelog entry, renders the rest of its own pack (its namespace, its roles, the keeper and the engine's objects), and moves the platform file's `release` to its own. The other components are still at the versions they had, and [keep their files](#planning) until their turn. A last pull request, `Move tenir v0.5.0: done`, moves the component's version, unless another change starts in the same tick: its first pull request then moves the version too.

From the `keeper` step on, the gate judges with the new release too: its workflow takes the newest release among the one it names and those the platform files of the base and the head name.

### Where agents serve

A release of Tenir moves the `tenir` component, and whatever runs Tenir's image on the platform moves with it. Where a team has an agent placed, that is more than the keeper: the key relay in each of the door's two pods, and each team's session driver of two pods. Argo CD rolls them as it rolls the keeper, and what a caller may read meanwhile is what it reads when one pod of each goes:

- **A door pod that stops drains.** It tells its callers' connections to move to the other pod and waits for its requests in flight, at least 10 seconds and at most 315. A request in flight at 315 seconds is cut. The door's other pod answers meanwhile.
- **A session driver's rollout starts a new pod before it stops an old one,** and a new pod is ready for 30 seconds before an old one stops. One of the two pods leads, by the Lease `tenir-session-driver`. When the leader stops it hands the lease back and the other pod takes it within a second or two; a leader that crashes leaves up to 15 seconds. A caller whose request meets no leader reads a 503 with `Retry-After: 2`, the door's own, with `tenir-door-refusal: no-driver`, or the driver's. After a change of leader, an agent that runs `atOnce` sessions refuses to resume a suspended one, 503 with `Retry-After: 5`, for up to its `answerWithin` and 5 seconds. [Your first agent](first-agent.md#6-what-a-caller-reads) lists what a caller reads.
- **A release of Tenir waits for the drivers only where its change restarts the workers.** The keeper's hold for the session drivers, described under [Agent Substrate](#agent-substrate), is for the steps that restart the pool's workers: Agent Substrate's upgrade, a change of the pool's settings, and a repair that reverts one. The `image` step changes only the keeper's image, and asks nothing of the drivers; a later change whose files restart the workers waits for them, whatever opened it. A release does not start while an upgrade of Agent Substrate is held: held inside the upgrade, nothing else moves.

No scenario of the suite moves a release of Tenir under a serving agent. `agent-remove-tenir` shows the door's and a driver's pods replaced while Tenir is gone, and `agent-upgrade` an upgrade of Agent Substrate.

### When the new release does not start

If the new keeper never becomes ready, the old one is still running. Each step has 30 minutes from its merge for Argo CD to report it synced and healthy. Past that, the image step fails its checks, and the old keeper undoes its own move: a pull request, rendered by the old release, puts the old image back and opens one decision for ops. The keeper does not try to move itself again until ops have answered it, and then tries again whichever option they took; a pin of `tenir` stops it.

Tenir's keeper tests run both cases against a local Git host. On a cluster, only the first has run: on GKE, Tenir moved itself and then the platform, as [an upgrade on GKE](#an-upgrade-on-gke) shows. A new release that does not start has not been tried on a cluster.

## How a component upgrade runs

### Planning

On each tick with nothing of Tenir's open, the keeper compares the version of each component in `platform.yaml` with the version its pack pins. A component at another version, with no change under way, gets an upgrade: the pack's upgrade steps, in the pack's order. Argo CD comes first; otherwise a component that needs others comes after them. Only one component changes at a time, and while one change waits for an approval, the keeper opens no other change. The packs that only models need are the exception. They change one at a time among themselves, and only while nothing else of the platform is under change. Nothing else waits for them: a change of the rest starts, and goes on, whatever one of theirs waits for. [Packs](../reference/packs.md) says what a new release of Tenir does with a change of theirs that it finds under way.

Every move takes every step, a move within one minor release, such as `v1.0.0` to `v1.0.1`, too. A pack can mark a step `minorOnly`, which such a move then leaves out; no pack of this release does.

A release often moves several components. Until a component's turn comes, the record still has it at its old version, and the new release cannot render that version. So such a component keeps the files the record holds, byte for byte, and `REBUILD.md` keeps its commands. The keeper, the gate on the pull request and the keeper's judging of `main` all hold to this. They accept an old version only when the record they judge from already runs it, with the same parameters and the same local patches, and when its files say they are of that version. Any other version the release does not pin is refused, in a hand edit of `platform.yaml` too. So a change of a waiting component's parameters or patches is refused until it has moved. What the cluster needs, at the top of `REBUILD.md`, is what the new release says.

A component moves only once what its pack needs is at this release's version: AX and the workers wait for Agent Substrate. Agent Substrate's workers move with it, at its `worker-pools` step. When the charter pins one of the two at its old version, the other waits too.

### Steps

Each step is one pull request, titled `Move <component> <version>: the <step> step`. It carries the files the step renders, the updated `platform.yaml` and the move's changelog entry, `changelog/<cluster>/upgrade-<component>-<version>.yaml` with the version's dots written as dashes, such as `changelog/lab/upgrade-agent-substrate-v1-0-1.yaml`. Its branch is the entry's name with the step's: `tenir/upgrade-agent-substrate-v1-0-1-certificates`.

Once the step has merged, the keeper:

1. waits until Argo CD reports the revision applied, synced and healthy, to `platform/<cluster>/system/`, or to `platform/<cluster>/serving/` for a step of one of the packs that only models need. The step has 30 minutes from its merge for this, however long it waited for an approval; past that, it fails its checks;
2. carries out the step's action, if the pack names one, such as waiting for running runs or wrapping images;
3. runs the step's checks from the pack, such as a Deployment being ready or a Job having completed;
4. writes each check's result and evidence into the changelog entry, and opens the next step.

When every step has passed, a last pull request, `Move <component> <version>: done`, moves the component's version in `platform.yaml`. When the keeper starts another change in the same tick, such as the next component's move, that change's first pull request moves the version instead, and no pull request only says "done". It does not before an upgrade whose every step undoes by a revert, which no pack of this release has. Until a step renders a file, that file stays as it was committed: an upgrade moves each file at the step that renders it.

`tenir status` shows a change under way on the component's line, with the step it is at and its changelog entry.

### Undo

Every step names how it is undone:

| Undo | Meaning |
| --- | --- |
| `revert` | Reverting the commit restores the previous state. |
| `restore` | The previous state needs a backup that an earlier step took. |
| `none` | The step cannot be undone, so Tenir never takes it alone: it goes to ops. |

When a step fails its checks, the keeper opens a pull request titled `Move <component> <version>: the <step> step failed its checks`, with the evidence. It carries a decision for ops, `decisions/<entry>-<step>-check.yaml`, with two options: `retry`, which runs the step again, and `leave`, "Keep the component at its version for now". A later try that fails has a decision of its own, `decisions/<entry>-<step>-check-<n>.yaml` for try `n`, since a decision is answered only once. What else the pull request does depends on the step's undo:

- **A `revert` step in an upgrade whose steps are all `revert`**, which no pack of this release has: the whole upgrade goes back. The cluster's tree under `platform/<cluster>/` returns to the commit where the change began, as it was committed there, and the gate accepts it by comparing it with that commit.
- **Tenir's own `image` step**: the `tenir` component goes back to what it was where the move began.
- **A `restore` step**: Tenir does not restore by itself. The change stays at the failed step and waits for ops.
- **The `pause` step of AX's or Agent Substrate's upgrade**, a `revert` step in an upgrade that does not go back whole: its revert lifts the pause, so every task's schedule goes on while ops decide. The upgrade stays at its `pause` step, with its changelog entry still open; nothing else of it is taken back.

Until ops answer, Tenir makes no further change to that component, and installs nothing built on one it has not installed: every other component is built on Argo CD, and AX and the worker pool on Agent Substrate. While its change is still under way, as after a failed `restore` step, Tenir makes no change to the platform at all; it still runs proofs and repairs that change no platform file. Answer with [`tenir decide`](../reference/cli.md#tenir-decide):

```bash
tenir decide upgrade-ax-28c414720e32-pause-check leave
```

When the change stays at the failed step, as after a failed `restore` step, `retry` runs that step again. Argo CD runs a Job only when it creates it, and a Job whose manifest stays the same is never created again, so the keeper does it in two pull requests:

1. `Move <component> <version>: the <step> step again, its Jobs deleted first` takes the step's Jobs out of the tree. Argo CD deletes them, the failed one included. The decision's `retry` option names these Jobs.
2. Once Argo CD has applied that, `Move <component> <version>: the <step> step, try <n>` brings them back as they were. Argo CD creates them, they run anew, and the keeper checks the step again, with the same time to apply as the first try.

The gate judges both as the step itself, so ops approve them as they approved the step. A step that runs no Job goes straight to the second, which only starts the step's next try in the changelog entry. If Argo CD does not delete the Jobs, the keeper waits and says so in `tenir status`.

After a failed `pause`, `retry` opens `Move <component> <version>: the pause step, try <n>`, which pauses every task's schedule again. For Agent Substrate, whose upgrade rolls the worker pools, while a team has a placed agent that pull request opens and merges only once every team's session driver has led for a minute, as the pause's first pull request does; AX's upgrade rolls no pool, and its try does not wait. The keeper waits for the runs in flight to end, and the upgrade goes on from there; the schedules resume at its end. The gate judges that pull request as Tenir's own note, since the step it is at does not change. `leave` ends the upgrade at its pause step: `Move <component> <version>: left at the pause step` brings the cluster's tree under `platform/<cluster>/` back to the commit where the upgrade began, as it was committed there, which takes out the upgrade's marker and the files of the steps before the pause, and it closes the changelog entry. Anything else merged under that folder since, such as a person's change while ops decided, goes back with it: the pull request names those files. The schedules have run since the failure. As after any `leave`, Tenir does not plan the move to that version again, and a later release that pins another version plans a new move. What stays depends on the steps before the pause:

- **AX**: the pause is the upgrade's first step, so nothing of it stays. AX stays at its commit, and the entry ends `undone`: `leave` is the undo of the whole upgrade here, and the decision says so.
- **Agent Substrate**: the `certificates` and `node-agent` steps have run. The certificates and the node agent stay at the new version, as their Jobs left them, and every other part, the worker pools included, stays at the old one. Those steps undo by restoring, which Tenir does not do by itself, so no answer takes them back, and the decision offers none. The entry ends `failed`. The platform's check reads Agent Substrate as it is: its check `agent-substrate/versions` fails with `platform.yaml has <old version>, and the pack pins <new version>`, as it does for any upgrade that ops left.

A decision is answered once: a `leave` holds until a release pins another version, or until the crew that owns the decision takes it back by removing `decisions/<id>.yaml` from `main` in a pull request. The gate allows that removal for an answer of `leave` only, and refuses it for Tenir, for an open decision, for any other answer and for a withdrawn decision. Once the file is gone, the keeper asks again. Where the move was undone, it plans the move again, and asks again if its step fails again. Where the change still stands at a step later than the pause, nothing is planned again: at the step's next failed check the keeper asks again from that same step, under the same decision.

After a failed step later than the pause, such as AX's `prove`, `leave` does not end the upgrade in this release: the change stays at that step with every task's schedule paused, and the keeper checks the step again on every tick. It goes on with the upgrade if the step passes, and otherwise opens a pull request that the gate refuses, since the decision was already answered.

When the change was undone, `leave` keeps the component where it is: Tenir does not plan the move to that version again, and a later release that pins another version plans a new move. Tenir's own move is the exception: once the decision is answered, either way, the keeper tries the move again. To stop it, [pin `tenir`](#pin-a-component).

## What each pack's upgrade does

### AX

Once no run is running, AX's database is backed up before it moves, since a new commit may migrate AX's schema or move PostgreSQL to a new major version. A revert cannot take either back, so the backup step and every step after it are undone by `restore`: a failed step stops the upgrade there and goes to ops. The schedules stay paused from the first step until the workloads switch.

| Step | What happens |
| --- | --- |
| `pause` | The workloads' schedules are suspended, and the keeper waits until no run is running or waiting. |
| `backup-database` | `pg_dump` of AX's database, copied onto the volume `ax-backup` in AX's namespace, `ax-system` by default. Tenir takes the backup, and does not restore from it by itself. The volume is as large as the database's, `databaseSize`, from the same StorageClass. It stays after the move, and Argo CD neither prunes it nor counts it out of sync; ops delete it. Each move adds one dump, `ax-before-<commit>.dump`, to that volume and to the database's own volume; ops delete the old ones. Check: the Job `ax-upgrade-backup` has completed. |
| `database` | AX's PostgreSQL and the Job that makes its password move, now that no run is running. Checks: the Job has completed, and the database is ready. |
| `server` | AX's server, its roles and its network policy move to the new commit. Checks: the server is ready, `/healthz` answers, and a canary task runs. |
| `wrap` | The keeper wraps every placed workload's original image again, with the new commit's runner layer. |
| `objects` | AX's objects are applied again. |
| `prove` | The keeper runs every workload's scenarios against its newly wrapped image. A scenario whose runs fall short of its pass rule fails the step. |
| `switch` | The workloads move to their new images, and the schedules resume. |
| `clean` | What the old commit left is removed. |

The backup is what ops restore when a failed step leaves AX's database changed. A new major version of PostgreSQL does not read the data of the one before, and the `database` step does not convert it: a release that moves AX's database to one fails that step, and ops restore the dump into the new version.

AX's server and its runner have to come from the same commit, so an AX upgrade cannot be tried beside the running one on the same cluster. The workloads' proof comes after the server has moved, and a failed proof stops the upgrade there, with the schedules paused, until ops decide.

### Agent Substrate

The steps follow upstream's upgrade runbook. The steps that move a part of Agent Substrate run its installer as a Job in `tenir-install`, such as `agent-substrate-upgrade-node-agent`, under the installer's cluster-admin account. Every step but `pause` is undone by `restore`, so a failed step stops the upgrade there and goes to ops.

The install's own Job, `agent-substrate-install`, deploys every part at once. Upstream's runbook says not to do that before its last step, so the Job and its settings stay as they were committed until the step `installer`. The upgrade's Jobs read the new release's settings from a ConfigMap of their own, `agent-substrate-upgrade-settings`, which is there only during the upgrade. So nothing changes the database before the `backup` step has passed, and an upgrade undone before its last step leaves the install's Job and settings as they were.

| Step | What happens |
| --- | --- |
| `certificates` | The certificates move, and the upgrade's settings join the record. Checks: the Job completed, and the trust bundles are there. |
| `node-agent` | The node agent, `atelet`, moves. |
| `pause` | While a team has a placed agent, the upgrade does not start, and this step does not open or merge, until every such team's session driver leads, as for `worker-pools` below: nothing is paused for a roll that cannot go. The workloads' schedules are suspended, and the keeper waits until no run is running or waiting. The schedules resume when the move is done. Until then, the keeper refuses a run that someone asks for, with `409 Conflict`. If this step fails, its undo lifts the pause and the upgrade stays at this step while ops decide: `retry` pauses again and goes on from here, and `leave` ends the upgrade here, as [Undo](#undo) says. |
| `worker-pools` | While a team has a placed agent, the upgrade does not start, and this step does not open or merge, until every such team's session driver leads: the Lease `tenir-session-driver` in `tenir-runs-<team>` is held by a ready pod of the Deployment `session-driver`, and the keeper has seen it renewed within its duration, by its own clock. A team seen without a leader counts again once its driver has led for a minute. The keeper's status `awaitingDrivers` names the teams and since when, and that the schedules are paused; an open pull request of the step stays open with its merge held; if main moves past it meanwhile, Tenir closes it and opens it again from main, and the approval given to it does not carry over. The gate does not read the cluster, so a person can still merge that pull request by hand: merged so, it rolls the workers while a team's driver does not lead, and that team's sessions lose what they wrote since their last save. The `pause` pull request merged by hand pauses every task's schedule while this step is still held until every team's driver has led for a minute; if a team's driver does not lead within an hour of when Tenir first saw it down, the `pause` step fails and its undo lifts the pause. The upgrade's first pull request merged by hand starts the upgrade, whose steps go on until its pause, which waits for the drivers. Held before the upgrade starts, nothing of it has begun: Tenir's own release and a workload's coming-off still move, the wait has no end of its own but the drivers leading, and after an hour ops are told once. Ops can also take the upgrade away: if its first pull request is open, closing it declines the upgrade, and a pin of Agent Substrate in the charter at the version it runs holds the upgrade back. Held inside the upgrade, nothing else moves, Tenir's own release and a workload's coming-off included. A driver lost before the pause holds the `pause` step, and after an hour `node-agent` fails with the check `session-drivers`, Tenir closes an open `pause` pull request, and the decision for a failed step asks ops; nothing is paused, and the way on is to mend the team's driver and answer `retry` once it has led again for a minute: a `retry` before then fails again at once. A driver lost after the pause has merged holds this step with every task's schedule paused. If it leads again within an hour, the keeper goes on by itself once it has led for a minute. Past the hour, `pause` fails with the check `session-drivers`, Tenir closes an open `worker-pools` pull request, the pause's undo lifts the pause so the schedules go on, and the decision for a failed step asks ops: mend the team's driver and answer `retry` once it has led again for a minute, which pauses the schedules again and goes on to this step, or answer `leave`, which ends the upgrade at its pause, as [Undo](#undo) says. The keeper keeps looking at the drivers while ops decide. A `retry` waits until every team's driver has led for a minute: until then the try's pull request does not open, or does not merge if it is open, nothing is paused, and the status `awaitingDrivers` says so. Nothing rolls without a leader for every team. The check is made before the step, not during the roll: a driver lost while the pools roll is not seen, and the sessions on a worker that ends then lose what they wrote since their last save. The worker pools then roll onto the new release's template, one worker or a tenth of them at a time. The step passes once every worker is new and available, and no old one is left or still ending. Until then the keeper waits. It fails when Kubernetes says that the roll made no progress in time, which is 80 minutes for a pool, or 2 hours after the roll's start. Where the release moves the pool too, as a release that moves Agent Substrate does, this step moves `tenir-workers` whole, its version in `platform.yaml` included: a worker may not be newer than the node agent, nor the API server newer than a worker. The pool then has no move of its own. |
| `backup` | On every move, a patch's too, as upstream's runbook asks: `pg_dump` of Agent Substrate's database, copied onto the volume `agent-substrate-backup` in `ate-system`. Tenir takes the backup, and does not restore from it by itself. The volume stays after the move, and Argo CD neither prunes it nor counts it out of sync; ops delete it. Each move adds one dump, `atepg-before-<version>.dump`, to that volume of 1 GiB and to the database's own volume; ops delete the old ones. |
| `api-server` | The API server moves. |
| `controller` | The controller moves. |
| `network` | The router and the egress gateway move. |
| `sandbox-config` | The sandbox configuration moves. |
| `rest` | Everything else moves: the identity server, the credential provider, the snapshot store, the database and the resource definitions. |
| `installer` | The install's Job, its settings and the access policy move to the new release in the record, so that the record alone builds the platform at that release. Both Jobs run again: the install's finds every part already moved, and the other writes the same access policy. Checks: both Jobs completed. |

### Where agents serve

An upgrade of Agent Substrate does not pause an agent: a session has no end to wait for, so its callers go on calling through the whole move.

- **Before the workers roll, every team's session driver leads.** The upgrade does not start, and its `pause` and `worker-pools` steps do not open or merge, until every team with a placed agent has a session driver that leads (see `worker-pools` above). When they all lead, the evidence of the step before each of them, `node-agent` and `pause`, holds the passed check `session-drivers`, which names the teams and the step that opens: `every team with a placed agent has a session driver that leads: growth, so the worker-pools step of agent-substrate opens`. On a platform with tasks only the keeper asks nothing about drivers, and the evidence holds no such check.
- **During the roll, a session moves to another worker.** Each worker holds `SIGTERM` back while its team's session driver suspends the sessions on it, and the next request resumes each on a new worker. The suspend waits for the session's requests in flight, for 2 minutes at most after the worker is marked for deletion; then the session is suspended, and a request still in flight is cut.
- **The router and the egress gateway move together, in the `network` step,** after the API server and the controller, each in a step of its own. A session driver's call to the API server can fail while it restarts; the driver tries again what Agent Substrate marks as retryable. An old router pod stops taking requests and drains, within the 60 seconds Agent Substrate gives it; a request still open when it ends is cut.
- **What a caller may read** during the move, beside its answers:
  - an answer that asks it to try again and says why, while its session resumes or the driver makes room for it: a `503` from the router that says the session is still resuming, or that it could not resume the actor yet (`actor … unavailable`, such as no worker with room while the workers roll), its `504` `… request timed out`, or the driver's own "try later" with its `Retry-After`. Each comes with a resume, and a caller tries again, as it should. A resume that the router finishes while it holds the request reads as a slower answer, with nothing to try again;
  - a "try later" because the team's session driver does not lead: the door's (`tenir-door-refusal: no-driver`) or a driver replica's that does not lead. That is no resume. Through the roll every team's driver leads, so this lasts no longer than one change of leader, a few seconds;
  - a request cut with no answer, or Envoy's `502` or `503` for a connection reset or refused, while its worker or the router is replaced.

  A session suspended before the upgrade is resumed from its snapshot by the first request after it, on a new worker.
- **The sandbox configuration does not change from `v1.0.0` to `v1.0.1`.** The `sandbox-config` step applies the same `SandboxConfig` at both releases, so this move does not show a snapshot written under one configuration and read under another.

What Tenir does not check: after the `sandbox-config` step, Tenir resumes no suspended session of its own to see that it still starts. The first such resume is a caller's. The suite's scenario `agent-upgrade` shows a session suspended before the move resumed after it with its files, from a caller's side. In its run on a kind cluster of two nodes on 2026-12-16 that session read its note 0.9 seconds into its first request after the upgrade, on a new worker (see [How Tenir tests upgrades](#how-tenir-tests-upgrades)).

### Worker pool, Argo CD and Tenir

- **Worker pool**: one step, `pool`, which renders the pool at the new release, undone by `restore`. It is taken only when the pool moves and Agent Substrate does not: otherwise Agent Substrate's `worker-pools` step moves the pool.
- **Argo CD**: one step, `argo-cd`, which applies upstream's manifests at the new release, undone by `restore`.
- **Tenir**: the two steps above, `image` and `keeper`.

## How often Argo CD looks at the record

Each step waits for Argo CD to see its merge before Argo CD applies it. The `argo-cd` pack sets how often Argo CD looks, in its `argocd-cm`: `timeout.reconciliation`, from the parameter `polling`, 30 s, and `timeout.reconciliation.jitter`, from `pollingJitter`, 10 s. Argo CD then refreshes each application every 30 to 40 s, and its repo-server keeps what `main` points at for 30 s. With Argo CD's own defaults, it refreshes every 2 to 3 minutes and keeps a branch for 3, so a merge waits up to about six minutes. On kind, a merge waited about half a minute on average for Argo CD to begin with the pack's values, and at most about a minute, where Argo CD's defaults took two to three minutes on average.

A change of either parameter in `platform.yaml` is a `platform-patch`. It rolls Argo CD's application controller and repo-server, which read the two values only when they start. When Tenir moves to a release whose values differ, its first change to the platform after the move carries them, as it carries every file the release renders differently.

On a cluster whose own Argo CD Tenir reuses, as `tenir install --gitops argo-cd` sets it up, Tenir does not change Argo CD's settings, and Argo CD keeps its own. To get the same waits, set the two keys in its `argocd-cm`, then restart the two that read them:

```bash
kubectl -n argocd patch configmap argocd-cm --type merge -p '{"data":{"timeout.reconciliation":"30s","timeout.reconciliation.jitter":"10s"}}'
```

```bash
kubectl -n argocd rollout restart statefulset/argocd-application-controller deployment/argocd-repo-server
```

A shorter time means more requests to the record's host: each look asks it what its branches point at.

## What ops approve

The gate judges each step by the class and the undo its pack gives it, and the move of the component's version by the pack's `moves`: a move within one minor release by `moves.patch`, any other by `moves.other`. The charter's `authority` then says whether Tenir may go alone or must ask. The charter that `tenir init` writes says:

```yaml
authority:
  platform-patch: alone
  platform-upgrade: ask
```

Every upgrade step in this release's packs is of the class `platform-upgrade`. So with that charter, ops approve every step of every upgrade, Tenir's own included. The end of a move within one minor release is a `platform-patch`, which Tenir merges alone; that of any other move is a `platform-upgrade`, which ops approve. In the next change's first pull request, ops approve both at once.

To approve, someone in the charter's `people.ops` approves the pull request on GitHub. An approval starts no run of the gate, so the keeper asks the gate to judge the pull request again, and merges it once `tenir/verify` has passed. `tenir status` lists the pull requests that wait for approvals, and from whom.

To let Tenir upgrade without asking, ops set `platform-upgrade: alone` in the charter, through a pull request of their own. A step whose undo is `none` still goes to ops.

## Pinning and holding

### Pin a component

```bash
tenir pin ax 28c414720e32 --cluster lab --until 2027-01-31 --reason "Stay on the commit our scenarios passed on"
```

`tenir pin` opens a pull request, in your name, that adds the pin to the charter's `pins`. It is ops' change to the charter, so it passes the gate as theirs: merge it once `tenir/verify` has passed. The component is named by its pack: `agent-substrate`, `argo-cd`, `ax`, `tenir` or `worker-pool`.

While the pin holds:

- when the pin names another version than the release carries, the component stays where it is, and `tenir status` lists it under "Held by the charter's pins", with the pin's reason and end date;
- a component that is not installed yet stays out, unless the pin names the version the release carries;
- a component that needs a pinned one waits with it, and so do Agent Substrate and its workers for each other: the packs of one release are tested together;
- while AX stays at another commit than the release's, no new workload is placed, since its image would be wrapped for the new commit;
- a pin at the version the release carries lets the move go ahead;
- a pin of `tenir`, whatever its version or end date, stops the keeper from moving itself.

A pin holds a component back; it never moves it to the pin's version. With `--until`, a pin of any other component stops holding after that day, and the next tick plans the move. To remove a pin before then, ops delete it from the charter in a pull request.

### Hold the cluster

```bash
tenir hold --cluster lab
```

`tenir hold` opens a pull request that sets the charter's `state` to `held`. Until you merge it, Tenir is not held, and the command says so with the link and ends with status 2, since it waits on you. On a cluster that is held already, it says so and opens nothing. Once it has merged, the keeper makes no change at all, and the gate fails every pull request from Tenir, approved or not. The merge runs the gate again for every open pull request. Scheduled runs go on. A change under way stays at the step it had reached.

```bash
tenir release --cluster lab
```

`tenir release` opens the pull request that sets the state back to `active`. Once you have merged that, the keeper goes on from where it stopped: the change under way is in `platform.yaml`. The hold and the release moved the default branch, so a pull request of Tenir's that was open meanwhile is built again on its head, and ops approve it again: an approval given while it was held was of a head that no longer exists.

### Decline a move

Closing the first pull request of a move without merging it declines the move. Tenir records that in the changelog and does not open the same move again.

To take it back, ops remove the decline's file, `changelog/<cluster>/<entry>.yaml`, from `main` in a pull request, then reopen the move's pull request. The gate allows that removal for an entry whose outcome is `declined`, by ops and under their approval, and refuses it for Tenir and for every other entry. `tenir status` names both under "Closed without a merge".

## A first build is one pull request

On a cluster that holds nothing but what `tenir install` applied, the keeper builds the platform in one pull request, which one approval from ops covers, and checks it step by step after it merges. While the build is under way, `platform/<cluster>/platform.yaml` has `build`: the build's changelog entry, and the commit it began from. Every other change is one step per pull request, as before.

- A record of an earlier release needs nothing: it has no `build`, and reads as before. A cluster with a platform goes on as it did.
- A change under way at the upgrade goes on step by step. Its components carry `change`, so the cluster is not empty, and the keeper of this release continues it from the changelog, as the one before would have.
- A release before this one cannot read a platform file with `build`. Its gate fails such a pull request closed, since its `tenir follows` cannot read the release the file names. So bring the gate's workflow to this release before the keeper builds an empty cluster: see the next section. A record that `tenir init` makes has it.
- A keeper of an earlier release stops on a record with a build under way, as it stops on any record it cannot read. Let the build end before going back.

## A platform with placed agents

From the release that places agents, `platform/<cluster>/platform.yaml` lists them under `agents`. A platform file without agents is byte for byte what it was, and an earlier release reads it as before.

- **An earlier release cannot read a platform file that lists an agent.** Its keeper stops on the record, as on any record it cannot read, and its gate fails every pull request.
- **Tenir takes no placed agent off yet, and nobody may change the platform file by hand.** Taking an agent off comes with retiring, and the gate refuses any person's change to `platform.yaml` or to a generated file.
- **So a roll back past this release with an agent placed needs a change that goes round the gate:** a change, merged without the gate, that takes every agent out of the platform file and its generated files, before you go back to the earlier release. With no agent placed, roll back as before.

## A charter that names anything for models

This release serves no model yet, and its charter can already hold what models need. `tenir init` and `tenir onboard` write it only with `--for models`, which this release refuses.

- **Release 0.9.0 cannot read such a charter.** It refuses any of these: the classes `model-climb` and `model-expose` under `authority`, `gpus`, `checkpoints`, `gpus` or `proofs` in an allocation, `mustReuse.prometheus`, and a `mayRun` entry of type `model`.
- **Its keeper stops on the record,** as on any record it cannot read, and its gate fails every pull request.
- **So take all of it out of the charter before you go back to 0.9.0,** in a pull request that this release's gate still judges. With none of it in the charter, go back as before.

## A platform with tasks only gets a new installer image

From the release that places agents, the `agent-substrate` pack pins a new image for Agent Substrate's installer, at the same Agent Substrate version, `v1.0.1`: `substrate-installer:v1.0.1@sha256:5ff289f4a6b2e3044e1c499457c06651a93204b1668898b0aaffc01b07a7b448`. A patch baked into it gives the egress gateway an init container, `merge-upstream-ca`, on every platform, with agents or without. Besides the run names below, this is the one change of this release to a tasks-only platform's files and pods.

- **The generated files change by that digest.** The install Job and the access policy's Job name the new image. Nothing else of Agent Substrate's files moves. The uninstall Job, which Tenir writes only when it removes Agent Substrate, will name it too.
- **Tenir opens no change for it alone.** The component's version and parameters are the same, so the plan has nothing to move. The files reach the record with the first change of the platform that the keeper of this release opens, since every such change writes each file that this release renders differently. When Tenir moves itself, that is the `keeper` step, a `platform-upgrade`: with the charter that `tenir init` writes, ops approve it. A later change is judged by its own class, and the files go with it with no decision of their own.
- **When that change merges, Argo CD creates the changed Jobs again.** The install Job runs Agent Substrate's whole deploy as cluster-admin once more, and the egress gateway's pods restart once. Their init container adds the CA of Agent Substrate's `servicedns` signer to the roots they trust, so every task's egress also trusts the certificates that signer issues, the door's among them. The platform check `egress-trust` is asked only while the record has an agent.
- **Copy the image first where the charter names a mirror.** The keeper looks in the mirror before a component's move, and this change is none, so it does not look for this image. Run `tenir copy-images` for the new release before Tenir moves, as [above](#before-an-upgrade-copy-the-images). A Job whose image the mirror lacks cannot start.

## A task's run is named with two hyphens

From the release that places agents, a task's plain run is `<workload>--<run id>` in Agent Substrate, where earlier releases name it `<workload>-<run id>`.

- **A roll back with a run in flight can leave that run's task behind.** It does when the run's driver does not end it (a run's driver deletes its own task when it ends). Tenir of an earlier release (its run driver and its keeper) does not read the new name as a run of the workload: it neither deletes the task as an earlier run's nor sweeps it if its driver was killed. The task stays in Agent Substrate, with its reach, until someone deletes it.
- **So let the runs in flight end before you roll back.** To find a task left behind, look in AX for a task named `<workload>--<run id>` in the team's atespace (the team's name). It is deleted through AX; this guide gives no command for it.

## The gate's workflow

The gate's workflow, `.github/workflows/tenir-verify.yml`, belongs to ops, and Tenir never changes it. It follows Tenir's upgrades by itself: it judges with the newest release among the one it names and those the record's platform files name.

When a release changes the workflow itself, a record made with an earlier release keeps its own copy until ops replace it. Write the new release's copy with `tenir init` in a scratch directory, with any arguments, and take only that file into the record through a pull request in an ops member's name:

```bash
tenir init --dir /tmp/gate --cluster lab --ops "$(gh api user --jq .login)"
gh repo clone acme/record record-gate && cd record-gate
git switch -c gate-workflow
cp /tmp/gate/.github/workflows/tenir-verify.yml .github/workflows/tenir-verify.yml
git commit -am "The gate's workflow of Tenir $(tenir --version | cut -d' ' -f2)" && git push -u origin gate-workflow
gh pr create --fill
cd .. && rm -rf record-gate /tmp/gate
```

A change under `.github/` needs ops; opened by someone in ops, it passes as theirs.

### The release after 0.9.0: a merge into the branch counts as a push

The new workflow reads who pushed as the keeper of this release does. It also counts who merged another pull request into the branch, and who pushed before the branch was deleted and made again, and it says that who pushed is not known when the activity does not reach the branch's creation. An earlier copy misses those, and a copy from before 0.6.0 names nobody who pushed. The keeper judges `main` by all of them, so it may refuse a commit whose check passed. Replace the workflow, as above, once the keeper runs this release.

### The release after 0.7.0: the keeper checks the images

From this release the new workflow reads no workload's image, and the keeper checks them alone. An older keeper checks no image, so move in this order:

1. **Move the keeper first.** Let it move itself to this release, and check that it judges `main`: its Argo CD applications must keep a pin. If its log says `Argo CD's applications do not keep a pin yet`, do not go on: let the platform's next change bring the new applications. Where Tenir reuses your own Argo CD, apply them again from the record. The log must not say that line after the keeper starts again.
2. **Give the keeper the registry's read credentials**, in the Secret `tenir-registry-read`, if the registry is private.
3. **Replace the workflow**, as above. Until you do, a placement's check fails with a message that the sign-in cannot be read: the old workflow's container cannot read the runner's sign-in, and `tenir verify` no longer goes on without it.
4. **Clean up the secret `TENIR_REGISTRY_AUTH`.** The onboarding of 0.8.1 and earlier may have put push credentials there when it got no read-only file. Replace them with read-only ones, or delete the secret if the workflow's own token can pull Tenir's image.

## An upgrade on GKE

On 2026-12-04, a platform on one GKE node moved from Agent Substrate v1.0.0 to v1.0.1. Tenir moved too: from a build of 0.7.0 to a test build of `main`, numbered 0.7.900 and never released, which pins v1.0.1. The sample task `echo` was kept before the upgrade. The charter was the one `tenir init` writes, so ops approved every step. The test gave those 13 approvals in ops' name. Nothing was done by hand on the cluster.

First, `tenir copy-images` copied the new images, from 02:18:08 to 02:20:19 (UTC). Then came 14 pull requests, in this order:

| Merged | Pull request | What the cluster showed |
| --- | --- | --- |
| 02:21:36 | `Move tenir v0.7.900: the image step` | |
| 02:24:17 | `Move tenir v0.7.900: the keeper step` | The new keeper took over |
| 02:27:17 | `Move agent-substrate v1.0.1: the certificates step` | Its Job ran for 12 s |
| 02:29:47 | `… the node-agent step` | Its Job ran for 22 s |
| 02:32:47 | `… the pause step` | |
| 02:35:17 | `… the worker-pools step` | All three workers ran v1.0.1 by 02:35:55, and the API server still ran v1.0.0 |
| 02:37:47 | `… the backup step` | The backup Job ran from 02:38:16 to 02:38:31: a dump of 22 tables, at schema 1, on its own 1 GiB volume |
| 02:40:17 | `… the api-server step` | The API server's v1.0.1 pods were made at 02:40:48 |
| 02:43:47 | `… the controller step` | |
| 02:46:47 | `… the network step` | |
| 02:49:47 | `… the sandbox-config step` | |
| 02:52:16 | `… the rest step` | |
| 02:55:47 | `… the installer step` | `agent-substrate-install` ran again, from 02:56:16 to 02:56:44, for the first time since the install. Then the access policy's Job ran |
| 02:58:16 | `Move agent-substrate v1.0.1: done` | It needed no approval: the end of a move within one minor release is a `platform-patch` |

Tenir's own move had no `done` pull request: the next change's first pull request moved its version, as [steps](#steps) says.

After the upgrade:

- `tenir status` showed every component at its new version, and the task still kept:

  ```text
  $ tenir status
  tenir: Tenir 0.7.900, idle at c706541; 76 ticks, the last at 2026-12-04T02:59:41.483227471Z

  Components
    NAME             VERSION       WHY
    argo-cd          v3.6.1        The cluster has no GitOps engine.
    tenir-workers    v1.0.1        The accepted workloads' runs, and AX's canary task.
    ax               28c414720e32  Tasks are AX tasks.
    tenir            v0.7.900      Tenir 0.7.900 is released.
    agent-substrate  v1.0.1        Tasks run in gVisor sandboxes on Agent Substrate.

  Workloads
    NAME         STATE  WHY
    growth/echo  kept   its scenarios passed at 6af82cab0f70: says-its-goal: 2 of 2 runs passed, 2 needed
  ```

- The database's schema numbers were the same as before, as upstream says of v1.0.1.
- A run asked for at 02:58:36, while the runs were still paused, was refused with `409 Conflict`. One asked for at 02:59:16 ran and succeeded.

The whole upgrade took 40 minutes, from the start of the copy to the last merge. This was a patch release, so it shows no migration of the database. No step failed, so it shows no undo or restore either.

## Known limits

- **Runs pause.** From the `pause` step until the move is done, a run that someone asks for is refused with `409 Conflict`. This is by design.

## How Tenir tests upgrades

- **AX.** An end-to-end scenario builds the platform with the previous release's AX commit and keeps two sample workloads on it. The keeper then runs with this release's packs and moves AX through all nine steps, and both workloads must end kept and running on the new commit, with every step and its evidence in the changelog entry.
- **Agent Substrate.** An end-to-end scenario builds the platform with Agent Substrate `v1.0.0` and its workers, and keeps a sample workload on it. The keeper then runs with this release's packs and moves both to `v1.0.1`. Every step's Job must run, the workers and the API server must move to the new images, the API server only after the database's backup, and the workload must still run. This scenario has not run yet. The same move ran on GKE, outside the suite, as [an upgrade on GKE](#an-upgrade-on-gke) shows.
- **Agent Substrate under a serving agent.** The suite's scenario `agent-upgrade` upgrades Agent Substrate under a serving agent. It builds a platform with Agent Substrate `v1.0.0` on two nodes, where the notes sample is placed by the product's own path. Session A keeps a note and is suspended before the upgrade; session B keeps a note and is read every 22.5 seconds, half the sample's `suspendAfter`, in a loop of its own, and its state in Agent Substrate is read as the workers begin to roll; session C keeps a new note every 5 seconds through the whole move. The keeper then moves Agent Substrate to `v1.0.1`, ops approving each step. The scenario judges the `session-drivers` check in the evidence of the steps before the pause and the roll, the move as the scenario above judges it, and every answer B and C read against the step then running. It lets through: an answer that asks for a retry and says why (the router's "still resuming", its `503` "actor … unavailable" and `504` "… request timed out", and the driver's own "try later" while a session opens or makes room), retried with no bound but the call's 120 seconds; a "try later" because no driver leads, retried, and failed between the start of the pause and the end of the roll when such answers span more than two durations of the driver's lease (30 seconds, one change of leader); a request cut once in a call, only from the start of the step that replaces the workers or the router until its drain time and 30 seconds after it is done (150 seconds after `worker-pools`, 90 after `network`), retried; and a failed exec of the suite's own into a caller's pod, which is the suite's and not the door's, failed past three. Anything else fails, and so does a call not answered within 120 seconds. B and C must have moved to new workers, whose old ones are gone, and the session driver's log must say it suspended each for a draining worker. Then A, B and C must read every note they were answered for, a new session must keep one, and the keeper's platform checks must pass within six minutes, since Argo CD prunes the upgrade's Jobs only after its last change merges. The door is installed at this release before the upgrade and does not roll during it, so a request cut by a roll of the door is not shown. In its run of 2026-12-16, on a kind cluster of two nodes in a hosted runner, the eleven steps took a little over seven minutes from the release being available to the keeper going idle. B and C each ran on a worker of the old pool before the upgrade and on one of the new pool after it, and the session driver suspended each once for a draining worker, in 275 and 154 milliseconds. B made 20 calls and C 89 during the upgrade: every one was answered plainly, with no retry asked, none cut and none refused, and the longest that began while the workers rolled took 0.49 seconds. A read its note 0.9 seconds into its first request after the upgrade, C read all 90 of its notes, a new session kept and read one, and the platform checks passed 23 seconds after the keeper went idle. One run on one small cluster: it shows that the path works, not how long a larger platform's upgrade takes or what its callers wait.
- **The previous release's installer in the suite.** Both scenarios above build with the suite's previous pack of Agent Substrate, whose installer image is built from this release's installer sources, with this release's patches, at `v1.0.0` (`substrate-installer:v1.0.0-previous`); Agent Substrate's own images are `v1.0.0`'s. Against the installer first published for `v1.0.0`, its patches leave out the router's `PodMonitoring`, a kind that only GKE defines, whose apply fails the install on kind; drop atelet's GKE credential provider paths, which keep it from starting on other nodes, and put the node's own back where the charter names them; use the pod's own account in a pod, where the installer fetched GKE credentials with `gcloud`; size the bundled PostgreSQL's volume from the charter; point both snapshot sidecars at the Secret the charter names; and make the egress gateway trust the door's certificate. The scenario with a task builds from a charter that names no snapshot bucket, and on a cluster that is not kind the installer asks for a GCS transfer account when no `s3://` location is set, so its install may still stop there; it has not run on the rebuilt installer.
- **Several components in one release.** The keeper's tests drive Tenir's own move, then Agent Substrate with its workers, against a local Git host with the gate, with the keeper's judging of `main`, and AX after them. On GKE, Tenir's move and then Agent Substrate's with its workers ran on a cluster. A release that also moves AX has not.
- **Tenir itself.** Covered by the keeper's tests against a local Git host, and run once on GKE. A new release that does not start has been tried against the local Git host only.

See [Testing](../contributing/testing.md) for how to run them.

## Related

- [Setting up the gate](gate-setup.md)
- [`tenir pin`, `hold` and `release`](../reference/cli.md#tenir-pin) in the CLI reference
- [The record repository](../reference/record.md), for `platform.yaml`, the changelog and the charter's `pins` and `authority`
- [Packs](../reference/packs.md), for `moves`, `steps` and `checks`
