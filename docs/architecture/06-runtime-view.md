# 6. Runtime view

This page shows Tenir at work: what the keeper does on each tick, how a change travels from a need to a merged, applied, checked and recorded state, how the gate judges a pull request, and how a failed step is undone. It is for contributors changing the keeper or the gate, and for operators who want to know what Tenir will do on their cluster.

Most scenarios are told twice: as numbered steps, and as a sequence diagram. The parts are those of [5. Building block view](05-building-block-view.md); a person is drawn as a figure, and everything else as a box.

## How the keeper decides what to do

The keeper ticks every 30 seconds. One keeper acts at a time: it holds a Lease in `tenir-system`. The Deployment has one replica, so a second keeper exists only while a new one rolls out, and it waits on standby until the lease is free. A keeper that is asked to stop lets a tick under way end, within 20 seconds, and gives the lease back; the one on standby asks for it every two seconds, so it takes over within seconds. A keeper that is killed gives nothing back, and its lease runs out three ticks after it last renewed it. Each tick takes one look at the record and at most one step, in this order:

1. Read the record at the head of `main`. If a file in it is invalid, stop until it is fixed.
2. Observe: work out each workload's state, check the latest runs, find where each failure started, and tell a team when a workload's last run broke a promise for a reason it has not been told of.
3. If the record has no charter for this cluster, stop. If the charter is held, stop. Then withdraw each of Tenir's own open pull requests that the record no longer leads to, as [the security model](../security-model.md#availability) lists them: say why on it, and close it.
4. If a generated file on `main` differs from what its sources render to, open a decision for ops: adopt the edit as a local patch, or put the file back.
5. Bring AX's gateways and workspaces to what `ax/` holds, and delete the tasks that killed runs left behind.
6. Pick up new declarations, and move each trial and draft one step.
7. If one of Tenir's pull requests on `platform.yaml` is open, merge it when the gate has passed, and otherwise wait. The tick ends there either way, except when a person has moved `main` past the pull request, as holding and releasing the platform does: the gate judges a pull request against `main` as it is, so the keeper builds it again on `main`'s head, by the steps below, and it waits for its approvals again. When the record no longer leads to that change of a component, the keeper closes the pull request instead, with a comment that says why, and goes on. Nobody declined the change, so the record holds no decline, and the keeper opens it again if the record leads to it again. Tenir's other pull requests, such as a workload's placement, wait for a person, unless the keeper withdraws them in step 3.
8. If the first build is under way, check its next step once Argo CD is past the step's wave; when every step has passed, or one has failed, open the pull request that ends the build, done or undone. If a component's change is under way, move it on by one step, unless a decision holds it back. While a decision holds it back, the keeper still proves workloads and makes the repairs and decisions that touch no platform file.
9. Otherwise, on a cluster that holds nothing but what `tenir install` applied, open the first build: every component the plan installs, in one pull request, unless a decision or a declined build holds it back. Elsewhere, start the next planned change of a component, unless a decision, a declined pull request or ops' answer holds it back. Before it installs a component, the keeper looks at the cluster: a component already there at the version the release pins is adopted, in a change recorded as done at once, or built like the others in the first build; anything else of the platform that it may not take over stops it.
10. With nothing to plan: move Tenir to a newer release if one exists, place accepted workloads, prove placed workloads that have no proof, switch to a proven new version, pause or resume workloads by their decisions, repair, and retire drafts whose time is up.

The keeper has no state of its own. Which step is under way is in `platform.yaml`, what each step proved is in its changelog entry, and the open pull requests are on GitHub, so a keeper that restarts picks up where the last one stopped. During the first build it holds what each step's checks found until the pull request that ends the build writes it; a keeper that restarts checks those steps again, each a read of the cluster. A tick has two hours at most. Calls to GitHub, AX, registries and webhooks have time limits of their own; reads of the Kubernetes API have none, and `git` stops only when a transfer stalls. `/healthz` answers 503 once no tick has ended for two hours and two tick intervals.

## How a change flows

Every change follows the same path: a pull request, the gate, a merge, an apply, checks, and a changelog entry. Five cases show it.

### The first build

The first accepted workload needs Agent Substrate, a worker pool and AX, and Argo CD unless the charter's `mustReuse` names the GitOps engine already there. The keeper also carries Tenir itself as a component. The keeper's planner compares what the charter and the accepted workloads need with `platform.yaml`. On a cluster that holds nothing but what `tenir install` applied, every missing component goes into one change, the first build.

1. The keeper opens one pull request in its own name: "Build the platform on lab: 9 steps of 5 components". It changes `platform.yaml`, which lists every component without a change and names the build in `build`, with its changelog entry and the commit it began from. It adds every generated file of the platform, and the build's one changelog entry, with a step for each install step of each component. Its text lists each step with its class, its undo kind, what it applies and its checks, and the rights and the cost of the platform.
2. The gate judges each step by its own class and undo kind, as it judges a component's change, and refuses a build on a cluster whose base holds more than Argo CD and Tenir as `tenir install` applied them. One approval from ops covers every step that asks for one.
3. Once `tenir/verify` has passed, the keeper merges it.
4. Argo CD applies the steps in their sync waves: Argo CD's own and Agent Substrate's installer access first, then Agent Substrate's install and access policy, then Tenir, the worker pool and AX. It applies a wave only once the earlier waves' objects are healthy. While the cluster is empty or being built, `tenir-system` tries a sync once, so a wave that fails stops the build.
5. The keeper takes the steps in order. A step is applied once Argo CD lists each of its objects as synced at the head of `main` and is past the step's wave: its operation has applied an object of a later wave, or has ended in success with the application healthy. Then the keeper runs the step's checks, as it would for a component's change. Each step has 30 minutes from the latest of the build's merge, the step before, and when Argo CD was given Tenir's application: a build that Tenir was taken off in the middle of goes on once Tenir is installed again, with the step's whole time. A sync that Argo CD ends failed fails its step at once. A Job of Agent Substrate's installer that failed and [may be tried again](../reference/packs.md#the-installers-jobs) has not ended, so Argo CD and the keeper wait for its next try; once it has used its tries or its 25 minutes, the step fails, and the undo says how many tries it had. While a step waits, the keeper looks in its namespaces for the one thing that explains the wait best, and its status quotes the cluster's reason: a volume claim's events, the scheduler's condition on a pod, or a container's state. It reads them with the `tenir-reader` role. A reason only informs: no reason ends a build before its limit.
6. When every step has passed, the keeper opens one more pull request, "Build the platform on lab: done", which writes every step's evidence into the build's entry, closes it `done` and removes `build`; from its merge on, `tenir-system` has Argo CD's retries again. When a step fails, that pull request undoes the build whole instead, as [below](#how-a-failed-step-is-undone).

```mermaid
sequenceDiagram
  accTitle: The first build
  accDescr: On a cluster that holds nothing but what tenir install applied, the keeper opens one pull request with every install step of every component. The gate judges each step by its own class, and an ops member approves once. The keeper merges once the gate has passed. Argo CD reads main and applies the steps in their sync waves. The keeper checks each step in turn once Argo CD is past its wave, and holds what each check found. When every step has passed, it opens the pull request that writes every step's evidence and ends the build.
  autonumber
  actor O as ops
  participant K as keeper
  participant R as record repository
  participant G as gate
  participant A as Argo CD
  participant API as Kubernetes API
  K->>R: open the build's pull request, with platform.yaml, every generated file and the build's entry
  R->>G: run on the pull request
  G->>R: tenir/verify, each step judged by its own class
  O->>R: approve once
  K->>G: run the gate again
  G->>R: tenir/verify passed
  K->>R: merge, once tenir/verify has passed
  A->>R: read main
  A->>API: apply system/, one wave after another
  loop each step, in the build's order
    K->>API: read the application tenir-system, until the step's wave is done
    K->>API: run the step's checks
  end
  K->>R: open the pull request that writes every step's evidence and ends the build
```

A fresh platform is built this way: Argo CD when there is none, in two steps (Argo CD, then Tenir's projects and applications); Agent Substrate in three steps (the installer's account, the install through upstream's installer, and Agent Substrate's access policy); Tenir itself, in one step that puts the keeper's own objects into the record; the worker pool; and AX in two steps (its database, then its server, whose checks include a canary task that runs a command in a sandbox). Agent Substrate's access policy step is a `reach` change, since it names who may reach Agent Substrate's router; every other install step is a `platform-install`. The first workload's placement follows as a change of its own.

### A change of a component

Every change after the first build is a pull request for each step. A component that a built platform still needs, such as a newer release of one, is planned as a change: its pack's steps, in order.

1. The keeper opens the first step as a pull request in its own name. It changes `platform.yaml` (the component and the step under way), the generated files the step renders, and the change's changelog entry.
2. The gate judges it. A step whose class the charter gives `alone` passes; one whose class is `ask` waits for ops to approve; one whose class is `never` is refused; one whose undo kind is `none` always waits for ops.
3. Once `tenir/verify` has passed, the keeper merges it.
4. Argo CD applies the merged revision. The keeper waits until Argo CD's application `tenir-system` is synced and healthy at the head of `main`, for at most 30 minutes from when the step's pull request merged.
5. The keeper runs the step's checks and any action the step names, such as waiting for runs to end or wrapping images again, and records each check with its evidence in the changelog entry.
6. If every check passed, the keeper opens the next step, or closes the change with the outcome `done`. When the plan has another change to start, such as the next component, the change closes in that change's first pull request; otherwise in a pull request of its own. If one failed, it undoes the step, as [below](#how-a-failed-step-is-undone).

An approval starts no run of the gate, so once ops approve, the keeper asks the gate's workflow to judge the pull request again. While a pull request has no verdict, the keeper also reads how the gate's run on it stands. It says so wherever the wait is shown, and asks for another run, ever more rarely, when one never started, broke off or was cancelled.

```mermaid
sequenceDiagram
  accTitle: A change of a component
  accDescr: The keeper plans a missing component and opens its first step as a pull request on the record repository. The gate judges it and posts tenir/verify; when the step's class asks ops, an ops member approves, and the keeper asks the gate to run again. The keeper merges once the gate has passed. Argo CD reads main and applies system/. The keeper waits until Argo CD's application tenir-system is synced and healthy, at most 30 minutes after the pull request merged, runs the step's action and checks, records them in the changelog entry, and opens the next step, the next change's first step with this change's end in it, or the done pull request.
  autonumber
  actor O as ops
  participant K as keeper
  participant R as record repository
  participant G as gate
  participant A as Argo CD
  participant API as Kubernetes API
  K->>R: open the step's pull request, with platform.yaml, its files and the changelog entry
  R->>G: run on the pull request
  G->>R: tenir/verify, passed or naming who must approve
  opt the step's class is ask, or its undo is none
    O->>R: approve
    K->>G: run the gate again
    G->>R: tenir/verify passed
  end
  K->>R: merge, once tenir/verify has passed
  A->>R: read main
  A->>API: apply system/
  loop until synced and healthy, at most 30 minutes after the pull request merged
    K->>API: read the application tenir-system
  end
  K->>API: run the step's action and checks
  K->>R: record each check, then open the next step, the next change with this one's end, or the done pull request
```

A component's end and the next component's first step are one pull request, so no pull request between two components only says that one is done. The keeper keeps an end apart only before an upgrade whose every step undoes by a revert, such as AX's: a failed step takes the cluster's tree back to the commit the upgrade began from, which must have the change before it done.

During an upgrade, a file that a later step names stays as it was committed until that step. Agent Substrate's install Job, which deploys every part at once, is named by the last step alone, so that the database's backup comes before anything that moves the API server ([Upgrading](../guides/upgrading.md#agent-substrate)).

A release that moves several components moves them one at a time, Tenir's own first. The rest keep the files the record holds until their turn, at the version the record already runs, and nothing else may be at a version the release does not pin. Agent Substrate's workers move inside its upgrade, between its node agent and its API server ([Upgrading](../guides/upgrading.md#planning)).

### A declaration, until the card

1. A team member runs `tenir declare`, which opens a pull request in their name with a minimal workload file.
2. The keeper picks it up. It checks that the author is on the team, comments with a mark so that it picks the declaration up once, and starts a wrap Job in `tenir-system`. The wrap Job inspects the image, appends AX's runner and pushes the result to the charter's registry.
3. The keeper starts the trial: the run driver, in `tenir-system`, runs the wrapped image once under the charter's draft allocation, with the hosts the declaration names and no credential. Its task and gateway, and a workspace when the declaration names repositories, live in AX's atespace `tenir-trial`.
4. The keeper completes the workload file from the trial and the image's labels, and posts the card, which holds the completed files after Tenir's mark. With a model key, an engine job words it. The keeper pushes nothing onto the person's pull request: a push of Tenir's would make it judged as Tenir's.

Until the cluster has a platform and the charter names a registry, there is nowhere to try the image. The keeper then reads the image's configuration itself, without a credential, and the card rests on that alone.

```mermaid
sequenceDiagram
  accTitle: A declaration, until the card
  accDescr: A team member runs tenir declare, which opens a pull request on the record repository. On its next tick the keeper reads it, and comments with its mark. It starts a wrap Job, which pulls the owner's image and the runner layer and pushes the wrapped image to the charter's registry; the keeper reads the wrap's result from its log. It creates the trial's gateway in AX, with a workspace when the declaration names repositories, and starts the trial, which runs the task through AX and writes its result onto its own Job. The keeper reads the result, and posts the card, which holds the completed workload file.
  autonumber
  actor M as a team member
  participant C as tenir CLI
  participant R as record repository
  participant K as keeper
  participant W as wrap Job
  participant REG as registry
  participant T as trial
  participant AX as AX
  M->>C: tenir declare, with the image and the team
  C->>R: open a pull request from declare/#lt;team#gt;/#lt;name#gt;
  K->>R: read open pull requests, and comment with the mark
  K->>W: start, in tenir-system
  W->>REG: pull the image and the runner layer, push the wrapped image
  K->>W: read its result from its log
  K->>AX: a gateway, and a workspace for any repositories, in the atespace tenir-trial
  K->>T: start, in tenir-system
  T->>AX: create, resume and delete the task
  K->>T: read its result from its Job
  K->>R: post the card, with the completed workload.yaml in it
```

### Acceptance, until the workload is kept

1. The person reads the card, edits the file if they like, and runs `tenir accept`. In their name, it commits the card's files that the pull request's head lacks, approves the pull request, and merges it once the gate has passed on its head. A file they changed after the card stays theirs. Everyone who pushed to the pull request is then on the team, so the gate counts them as its author. The gate checks that they are on the team and that the workload fits the charter; what goes beyond the team's share or reach waits for ops.
2. The keeper places the workload once nothing else is planned: a change of its own that wraps the image again (the same digest as the trial's) and adds the workload to `platform.yaml` with everything that renders from it.
3. The gate checks that what is placed is what was accepted, and that every generated file is what its sources render to. Once the placement is on `main`, the keeper checks that the wrapped image is the original plus exactly the runner layer, before Argo CD may apply it. A new team's first placement waits for ops, unless the charter says `team: alone`.
4. After the merge, Argo CD applies the team's namespace, quota and accounts under `system/`, and the workload's task template and CronJob under `apps/`. The keeper creates the workload's gateway in AX from `ax/`, and its workspace when the workload names repositories.
5. Once both applications are synced and healthy, the keeper proves the workload: it runs each scenario the stated number of times, each in a fresh sandbox. It records the result in a changelog entry of its own, `prove-<team>-<name>-<digest>`, which it merges alone. If the scenarios pass at the required rate, the workload is kept.

```mermaid
sequenceDiagram
  accTitle: Acceptance, until the workload is kept
  accDescr: A team member runs tenir accept, which commits Tenir's draft from its card onto the declaration's pull request, approves it and merges it once tenir/verify has passed. The keeper wraps the image again with a wrap Job, opens the placement pull request, and merges it once the gate has passed; the gate checks the placement against the accepted file, and every generated file. The keeper then checks the wrapped image against its original and pins Argo CD to the commit, and Argo CD applies system/ and apps/. The keeper creates the workload's gateway, and any workspace, in AX, waits until both of Argo CD's applications are synced and healthy, runs each scenario through AX, and opens and merges the proof's changelog entry. The workload is kept when its scenarios pass at the required rate.
  autonumber
  actor M as a team member
  participant C as tenir CLI
  participant R as record repository
  participant G as gate
  participant K as keeper
  participant W as wrap Job
  participant A as Argo CD
  participant AX as AX
  M->>C: tenir accept #lt;team#gt;/#lt;name#gt;
  C->>R: commit the card's draft, approve, and merge once tenir/verify has passed
  K->>W: wrap the image again
  K->>R: open the placement's pull request
  G->>R: tenir/verify, the placement against what was accepted
  K->>R: merge, once tenir/verify has passed
  A->>R: read main, and apply system/ and apps/
  K->>AX: the workload's gateway, and any workspace, from ax/
  K->>AX: each scenario, the stated number of times
  K->>R: open and merge the proof's changelog entry
  Note over K,R: kept, when the scenarios pass at the required rate
```

### A run

1. The workload's CronJob in `tenir-runs-<team>` starts a Job on schedule, or the keeper creates one from the CronJob when someone runs `tenir run`.
2. The run driver reads the task template from its ConfigMap and asks AX for a task under a name of its own. AX creates the task as an Agent Substrate actor in the team's atespace, with the workload's gateway, and the run driver resumes it.
3. Agent Substrate places the actor on a worker of the pool and starts the wrapped image in a gVisor sandbox. AX's runner runs the image's command.
4. The run driver follows the worker pool's log for the task's lines, up to the runner's exit record. It then deletes the task, waits for the actor's last usage record, and writes the result onto its own Job. The Job's deadline is the workload's `finishWithin`, plus two minutes for this.
5. On its next tick, the keeper reads the result, and the hosts the egress gateway refused, and checks the run. A run that broke its promise leads to a repair or a decision, and the team's webhook hears about it.

```mermaid
sequenceDiagram
  accTitle: A run
  accDescr: The workload's CronJob starts a run Job in the team's runs namespace. The run driver creates the run's task in AX, and resumes it. AX makes the task an actor in Agent Substrate, which places it on a worker and starts the wrapped image in a gVisor sandbox. The run driver follows the worker pool's log through the Kubernetes API up to the runner's exit record, deletes the task, waits for the last usage record, and writes the result onto its own Job. On its next tick the keeper reads the result and the egress gateway's refusals, and tells the team's webhook when the run broke its promise for a new reason.
  autonumber
  participant API as Kubernetes API
  participant D as run driver
  participant AX as AX
  participant AS as Agent Substrate
  participant K as keeper
  participant H as the team's webhook
  API->>D: start a Job from the CronJob, in tenir-runs-#lt;team#gt;
  D->>AX: create the task from the template, then resume it
  AX->>AS: an actor in the team's atespace, with the workload's gateway
  Note over AS: a worker starts the wrapped image in a gVisor sandbox
  D->>API: follow the worker pool's log, up to the exit record
  D->>AX: delete the task
  D->>API: wait for the last usage record, and write the result onto its own Job
  K->>API: read the result, and the hosts the egress gateway refused
  opt the run broke its promise for a new reason
    K->>H: one line and a link
  end
```

### An agent, from a declaration to a served agent

An agent, a workload that serves requests, goes through the same declaration and acceptance as a task, with these differences. [Your first agent](../guides/first-agent.md) walks the steps from a team's side, and the suite's scenario `agent-first` shows them on a real Agent Substrate.

1. A team member runs `tenir declare --agent --caller …`, which opens a pull request with a file of `type: agent` that lists its callers.
2. The keeper starts a stage Job, which copies the image into the charter's registry by its digest and reads its port, its volumes and its health check. No runner layer is appended: an agent is not wrapped.
3. Where the trial needs nothing a person must approve, the keeper tries the image once before it posts the card: it places a **draft version** in a change of its own, and a Job as the team's account `tenir-trial` calls it once through the door's **candidate route**, at the charter's draft allocation. Once it has the result, the keeper takes the draft version off. Otherwise the card says the image was not tried, and why.
4. The keeper posts the card. The person accepts it with `tenir accept`.
5. Once nothing else is planned, the keeper builds the platform for agents, if the cluster has none: Agent Substrate, the worker pool and the door, and no AX. In the scenario's charter, ops approve that pull request. The door's install carries the issuer of service account tokens that the cluster's API server names. If the keeper cannot read it, it does not install the door and says why. An install that is already open and that `main` moved past waits for the read, an hour at most, and is then caught up.
6. The keeper places the agent in a pull request of its own: the agent's entry, marked `trying`, its file in a ConfigMap in `tenir-runs-<team>`, the door's route to it, its actor template naming the staged image, and the team's session driver, with the team's scenario and trial accounts. The entry's file lists the trial account as its only caller, so no caller is let in yet.
7. Argo CD applies it. The keeper waits until every pod of the door holds the route, and the team's session driver has had time, two of its passes, to read the agent's file.
8. The keeper runs the trial again, at the agent's accepted size, through the candidate route. When it passes, the keeper opens and merges a pull request that takes the mark `trying` off the entry and nothing else, and the file lists the callers again. The gate checks that only the mark goes. Nothing is asked of ops.
9. The keeper waits for the door and the driver once more. The agent now serves its callers.

```mermaid
sequenceDiagram
  accTitle: An agent, from a declaration to a served agent
  accDescr: A team member runs tenir declare with the agent flag, which opens a pull request on the record repository. The keeper starts a stage Job, which copies the image into the charter's registry. Where it needs no approval, the keeper places a draft version, the agent trial calls it through the door's candidate route, and the keeper takes the draft version off and posts the card. The member accepts the card. The keeper opens the pull requests that build the platform for agents and place the agent, ops approve them, and Argo CD applies them. The keeper waits until the door and the session driver have the agent. The agent trial calls the agent again at its accepted size. The keeper opens a pull request that lets the callers in, and merges it, and the agent serves.
  autonumber
  actor M as a team member
  participant C as tenir CLI
  participant R as record repository
  participant K as keeper
  participant S as stage Job
  participant T as agent trial
  participant D as door
  participant SD as session driver
  participant A as Argo CD
  M->>C: tenir declare --agent --caller #lt;caller#gt;
  C->>R: open a pull request from declare/#lt;team#gt;/#lt;name#gt;
  K->>S: copy the image into the charter's registry by its digest
  opt the trial needs nothing a person must approve
    K->>R: place a draft version, and merge it
    K->>T: start, as the team's account tenir-trial
    T->>D: one call, on the candidate route
    K->>R: take the draft version off
  end
  K->>R: post the card
  M->>C: tenir accept #lt;team#gt;/#lt;name#gt;
  K->>R: open the pull requests that build the platform and place the agent, marked trying
  A->>D: apply the door, the route and the team's driver
  K->>D: read the routes each pod holds, and wait for the driver's passes
  K->>T: start again, at the accepted size
  T->>D: one call, on the candidate route
  D->>SD: who may call, which actor
  K->>R: open and merge the change that takes trying off
  K->>D: wait again; the agent serves its callers
```

### A caller's request

A request to `https://agents.tenir-door.svc/<team>/<agent>/<path>` meets, in order:

1. **The door's edge.** It drops every header the caller sent that begins with `ate-`, `x-envoy-` or `tenir-door-`, and checks the token in `Authorization: Bearer` against two issuers: the cluster's API server, for a pod's token, and Agent Substrate, for an actor's. It removes the token once it is verified.
2. **The team's session driver.** The route tells the door which team's driver to ask, and which agent. The driver answers from the verified claims, the agent's file and the headers, in this order: whether this replica leads; whether the route is the team's; who asks; which session or tenant; the paths under `_tenir/`, which it answers itself; whether the caller may call and which actor serves it; and a place to run. It refuses with a status and a sentence, or allows with one header, `ate-target-actor`.
3. **Agent Substrate's router.** The door sends the allowed request to the router over mTLS, and the router resumes the actor if it was suspended and passes the request on.
4. **The agent** answers, and the door passes the answer back.

If the driver does not answer within 3 seconds, the door answers 503 itself. The statuses a caller reads are in [your first agent](../guides/first-agent.md#6-what-a-caller-reads).

```mermaid
sequenceDiagram
  accTitle: A caller's request
  accDescr: A calling pod sends a request with its token to the door. The door verifies the token and asks the team's session driver. The session driver reads the agent's file, finds or opens the session's actor in Agent Substrate, and answers with the actor's name, or refuses. For an allowed request, the door sends it to Agent Substrate's router, which resumes the actor and passes the request to the agent. The answer goes back the same way.
  autonumber
  participant P as calling pod
  participant D as door
  participant SD as session driver
  participant AS as Agent Substrate
  participant AG as the agent, in its actor
  P->>D: request with its token and Tenir-Session
  D->>SD: who asks, on which route, for which session
  SD->>AS: find or open the session's actor, and make room if atOnce is full
  SD-->>D: ate-target-actor, or a refusal
  D->>AS: the allowed request, to the router
  AS->>AG: resume the actor, pass the request
  AG-->>P: the answer, back through the door
```

### How a session is kept

The session driver times each session of the team's agents, one pass every 30 seconds and at each request. It suspends a session idle for `suspendAfter`, saves one that runs past `saveEvery`, deletes one idle for `sessions.expireAfter`, ends one at its caller's `DELETE`, and keeps at most `atOnce` running by suspending the quietest. It suspends the sessions on a worker that is draining before the worker goes. It reverts a session to its last durable save when Agent Substrate reads it crashed, or when its process answered nothing to two requests in a row. One replica of the driver leads, by a Lease; when it goes, the other takes the lease at its next look, a second or two, and the door sends its questions to the replica that answers that it leads. [Your first agent](../guides/first-agent.md#7-how-a-session-lives) says what each of these is to a caller.

## How the gate judges a pull request

The gate is a workflow that `tenir init` writes into the record repository, `.github/workflows/tenir-verify.yml`, and that ops own. It runs on `pull_request_target`, so it always runs the default branch's copy of the workflow, never the pull request's.

1. GitHub runs the workflow when a pull request opens, moves, reopens, becomes ready for review or changes its base, when `main` moves, every six hours, by hand, and when the keeper asks: once one of Tenir's pull requests gains an approval, since an approval starts no run.
2. The workflow gets a token as the `tenir-verify` app, from the key in the environment `tenir-verify`, which only the default branch may use.
3. With Tenir's image at the workflow's own release, it fetches the pull request's base and head, and the commit each change under way began from, which `tenir starts` names.
4. `tenir follows` names the release to judge with: the newest of the workflow's own and those that `platform.yaml` names at the base and the head. The workflow pulls that release's image.
5. It reads the approvals of the head commit, and runs `tenir verify` with the base, the head, the author and the approvals.
6. `tenir verify` reads both revisions from Git, renders what the change touches, and judges every change against the base's charter. It reads no registry: the report says that the keeper judges the images.
7. The workflow posts `tenir/verify` on the head commit, as the `tenir-verify` app: passed when every change is allowed, and otherwise failed, with a report that names the approvals still needed or the reason for a refusal.
8. The keeper counts `tenir/verify` only from the app whose ID its Secret names, and merges only pull requests whose author is the charter's bot. `tenir accept` reads the check the same way.

The [security model](../security-model.md#what-the-gate-enforces) lists the rules the gate judges by.

```mermaid
sequenceDiagram
  accTitle: The gate judging a pull request
  accDescr: GitHub runs the gate's workflow on a pull request. The workflow gets a token as the tenir-verify app, pulls Tenir's image at its own release, fetches the base, the head and the commits that changes under way began from, picks the release to judge with, and pulls that release's image from the registry. It reads the approvals of the head commit and runs tenir verify, which reads both revisions, renders what changed, and judges every change against the base's charter. The workflow posts tenir/verify on the head commit as the tenir-verify app. The keeper reads that check, only from that app, before it merges one of its own pull requests.
  autonumber
  participant GH as GitHub
  participant WF as gate workflow
  participant V as tenir verify
  participant REG as registry
  participant K as keeper
  GH->>WF: run on a pull request, on main moving, every six hours, by hand, or as the keeper asks after an approval
  WF->>GH: a token as the tenir-verify app
  WF->>REG: pull Tenir's image at the workflow's own release
  WF->>GH: fetch the base, the head, and the commits tenir starts names
  WF->>REG: pull the image of the release tenir follows names
  WF->>GH: read the approvals of the head commit
  WF->>V: verify, with the base, the head, the author and the approvals
  V->>WF: every change judged against the base's charter
  WF->>GH: post tenir/verify on the head commit
  K->>GH: read tenir/verify from the tenir-verify app, then merge its own pull request
```

## How a failed step is undone

A step fails when one of its checks fails, or when Argo CD has not reported it synced and healthy within 30 minutes of when its pull request merged. The keeper then records the failed checks with their evidence and acts by the step's undo kind.

| Undo kind | What the keeper does |
| --- | --- |
| `revert` | In an install, it takes the component out of `platform.yaml`. In a removal, it would leave the component as it was; no removal step in this release's packs undoes by revert. In an upgrade whose steps all undo by revert, which no pack of this release has, it brings the whole cluster tree back, file by file, to how it was committed at the commit the change began from. The gate accepts that revert only because the tree equals that commit's byte for byte, since a release renders only its own versions. In Tenir's own move, whose first step the running release renders, it puts the `tenir` component back as it was where the move began. A revert step in any other upgrade, the `pause` of AX's and Agent Substrate's, lifts the pause in the upgrade's marker and leaves the change at that step, with its entry open: `retry` pauses again and goes on from there, and `leave` brings the cluster tree back to the commit the upgrade began from, as a whole revert does, and closes the entry. |
| `restore` | The release cannot render a restore, so the change stays where it is. |
| `none` | Nothing can be undone, so the change stays where it is. |

A failed step of the first build undoes the whole build instead, in one pull request: every component the platform did not hold where the build began comes out, Argo CD and Tenir stay as `tenir install` applied them, `build` goes, and the entry closes `undone`, with the steps that passed and their evidence, the failed one, and the others undone. The gate judges each component it takes out as a `platform-remove`, so ops approve it. Argo CD prunes the removed objects, the latest waves first. When the cluster gave a reason for the wait, the pull request and its decision open with it, in the cluster's words, and with what to do; what Argo CD and the checks said comes after. What Agent Substrate's installer made itself, such as its namespace and its database, stays, and the next build goes on with it. A volume claim that was refused stays too, and keeps its size: before a build that asks for less, delete it and its StatefulSet, with the two commands the pull request gives. The decision's options are to build the platform again, whole, or to leave the failed component out of the next build, with what needs it; for a step of Argo CD or Tenir, which cannot be left out, the second option builds nothing for now.

In every case the keeper opens one decision for ops in the same pull request, with two options: try the step again, or leave the component out (or keep it at its version, or keep it installed). With a model key, an engine job may also propose a local patch, as a pull request for ops that Tenir never merges itself; it does not when a whole upgrade was reverted. Until ops answer, a change that stays where it is holds back the whole platform: the keeper still proves workloads and makes the repairs that touch no platform file, and nothing else. After a revert, the keeper plans nothing more for that component, and goes on with the others that are not built on it. Every other component is built on Argo CD, whose applications bring its objects to the cluster, and a pack is built on what its pin needs, as AX and the worker pool are on Agent Substrate: while a component still to install waits for ops, what is built on it waits too, and the keeper reports that component held back.

```mermaid
sequenceDiagram
  accTitle: A failed step undone
  accDescr: A check of the step fails, or Argo CD's application is not synced and healthy within 30 minutes. The keeper records the failed checks with their evidence and builds one decision for ops. When the engine is on and the whole upgrade was not reverted, an engine job proposes a local patch, which the keeper opens as a pull request for ops and never merges. The keeper opens the undo pull request with the decision, and tells ops' webhook. The gate judges the undo, accepting a revert only when the tree equals the commit the change began from, and the keeper merges it. Ops answer the decision with tenir decide.
  autonumber
  actor O as ops
  participant API as Kubernetes API
  participant K as keeper
  participant E as engine job
  participant R as record repository
  participant G as gate
  participant H as ops' webhook
  K->>API: a check fails, or tenir-system is not synced and healthy in time
  Note over K: record the failed checks, and build one decision with retry and leave
  opt the engine is on, and the whole upgrade was not reverted
    K->>E: propose a local patch
    K->>R: open the patch as a pull request for ops, never merged by Tenir
  end
  K->>R: open the undo pull request, with the decision
  K->>H: one line and a link
  G->>R: tenir/verify, a revert only as the tree it began from
  K->>R: merge, once tenir/verify has passed
  O->>R: tenir decide, retry or leave
```

When ops answer `retry` to a step whose change stays where it is, the step runs again. Argo CD runs a Job only when it creates it, and a Job whose manifest stays the same is never created again, so the keeper opens two pull requests, each judged by the gate as the step itself. The first sets `rerun` on the change: the tree leaves out the step's Jobs, and Argo CD deletes them. Once Argo CD has applied it, the second clears `rerun` and starts the step's next try in the changelog entry: the Jobs come back as they were, Argo CD creates them, and they run anew. Since their bytes are the same as before, no later commit runs them again. A failed try after that has a decision of its own.

## How a failing workload is repaired

A failing workload is handled the same way, inside the charter's authority. The keeper first finds where the failure started: its own last change, the platform, the workload, its reach, or something outside such as the model provider. Then it repairs what it may: it reverts its own last change when that change undoes by revert, in a pull request the gate judges as a `platform-upgrade`; it raises the workload's memory limit inside the team's allocation when a run ended near it and the charter lets Tenir resize alone; or it runs the workload again, twice at most since its last good run. Each repair is a changelog entry, and each run is repaired once. What it may not repair alone becomes one decision for the crew that owns it.

## How Tenir moves itself

When Tenir moves itself to a newer release, the first step, rendered by the release that runs, changes only the keeper's image. The keeper's Deployment rolls with one pod more and none fewer, so the old keeper stays up, holding the lease, until the new one is ready. Then the old pod stops: its keeper gives the lease back, and the new keeper takes it within seconds. The new keeper continues the change from its changelog entry and renders the rest of its own pack. If the new image never becomes ready, the step fails its checks after its time to apply, and the old keeper reverts it.

The keeper looks for a newer release only when it has nothing else to do, no pin holds `tenir`, no decision about it is open, and ops did not decline the same move. [Upgrading](../guides/upgrading.md#how-tenir-moves-itself) says how it finds one.

```mermaid
sequenceDiagram
  accTitle: Tenir moving itself
  accDescr: The old keeper lists the tags of its image's repository in the registry and finds a newer release. It opens the image step, which changes only the keeper's image, and merges it once the gate has passed. Argo CD rolls the Deployment tenir-keeper with one pod more and none fewer. The new keeper starts on standby; once it is ready, the old pod stops and gives the lease back, and the new keeper takes it. The new keeper checks that the Deployment is ready, and opens the keeper step, rendered by the new release, then the pull request that closes the move, on its own or as the next change's first step. If the new keeper never becomes ready, the old one keeps the lease, the image step fails after 30 minutes, and the old keeper puts the old image back, with one decision for ops.
  autonumber
  participant OK as old keeper
  participant REG as registry
  participant R as record repository
  participant A as Argo CD
  participant API as Kubernetes API
  participant NK as new keeper
  OK->>REG: list the tags of its image's repository
  OK->>R: open the image step, the new image by digest
  OK->>R: merge, once tenir/verify has passed
  A->>API: roll tenir-keeper, one pod more and none fewer
  API->>NK: start the new pod, which waits on standby
  alt the new keeper becomes ready
    API->>OK: stop the old pod
    OK->>API: give the lease back
    NK->>API: take the lease, and check that tenir-keeper is ready
    NK->>R: open the keeper step, rendered by the new release, then done
  else it never becomes ready
    OK->>R: after 30 minutes, put the old image back, with one decision for ops
  end
```
