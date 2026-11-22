# Architecture

This page describes Tenir's parts, how they talk to each other, and how a change travels from a need to a merged, applied, checked and recorded state. It is for operators who want to know what they are installing, and for contributors finding their way around the code. The words it uses are defined in [concepts](concepts.md); who may do what is in the [security model](security-model.md).

## The parts

| Part | Where it runs | What it does |
| --- | --- | --- |
| **`tenir` CLI** | A person's machine, and the gate's CI job | Reads a cluster (`preflight`), writes a record's starting files (`init`), prints the manifests that start Tenir (`install`). Carries out a person's actions (`declare`, `accept`, `decide`, `pin`, `hold`, `release`, `retire`) as pull requests in that person's own name. Asks the keeper for state and runs (`status`, `run`, `runs`). In CI it is the gate (`verify`, `follows`, `starts`). |
| **Keeper** | One Deployment in `tenir-system` | Reads the record and the cluster, plans, opens and merges Tenir's pull requests, applies AX's objects, starts trials, wraps and engine jobs, proves workloads, checks runs, repairs, opens decisions and tells crews. Serves read endpoints and starts runs on demand. |
| **Gate** | GitHub Actions, in the record repository | Runs `tenir verify` on every pull request and posts `tenir/verify` as the `tenir-verify` GitHub App. |
| **Record repository** | GitHub | Holds the charter, workloads, decisions, changelog and the platform. The only durable state. |
| **GitOps engine** | Argo CD, in `argocd` | Applies `platform/<cluster>/system/` and `apps/` from the default branch. Tenir installs Argo CD when the cluster has no GitOps engine, and otherwise adds its two projects and applications to the one already there. |
| **Agent Substrate** | `ate-system`, plus a node agent on every node | Runs every actor in a gVisor sandbox on worker pods. Its router admits only listed identities; its egress gateway enforces each actor's reach and adds credentials outside the sandbox. It is installed and upgraded by its own installer, which Tenir runs as Jobs in `tenir-install`. |
| **Worker pool** | `tenir-workers` | The Agent Substrate worker pods that tasks run on, sized from the accepted workloads and the trial allocation. Every team's runs share it. |
| **AX** | `ax-system` | Runs a task as an Agent Substrate actor. Keeps gateways, workspaces and tasks in its own gRPC API and PostgreSQL. AX publishes no images, so Tenir's release pipeline builds them at the commit the AX pack pins. |
| **Engine** | One short-lived pod per job, in `tenir-system` | The part that calls a language model: it drafts a workload, explains a failure, words a decision or proposes a local patch. It reads evidence from the keeper and hands back a typed document, which the keeper validates. It is optional: without a model key the keeper does everything without it. |
| **Run driver** | One Job per run, in `tenir-runs-<team>` | Creates the run's AX task, follows it to its end, deletes it and writes the result onto its own Job. It needs AX and Agent Substrate, not the keeper. |
| **Wrap and trial Jobs** | `tenir-system` | A wrap Job appends AX's runner to an owner's image and pushes the result to the charter's registry. A trial runs a declared image once, with the run driver, before anyone accepts it. |

Everything Tenir ships into a cluster is one binary: the same `tenir` image is the keeper, the run driver, the engine job and the wrap Job.

## How they talk

```text
   a person                                   tenir-verify app
   tenir CLI                                         ▲ posts tenir/verify
      │ pull requests, approvals,                    │
      │ merges, in their own name                    │
      ▼                                              │
  ┌──────────────────────┐  every pull request  ┌────┴─────────────────┐
  │ record repository    │─────────────────────▶│ gate: tenir verify   │
  │ on GitHub            │                      │ in GitHub Actions    │
  └──────────────────────┘                      └──────────────────────┘
      ▲             │
      │             │ the default branch
      │             ▼
      │       ┌──────────────────────────────────────────────┐
      │       │ GitOps engine (Argo CD)                      │
      │       │ system/: shared components, cluster-wide     │
      │       │ apps/: CronJobs in tenir-runs-<team> only    │
      │       └──────────────────────────────────────────────┘
      │ pull requests, merges, comments, as tenir[bot]
  ┌───┴──────────────────────────┐
  │ keeper (tenir-system)        │──▶ webhooks: one line when a crew has something to do
  │ reads the cluster            │──▶ engine pods ──▶ the model's endpoint
  │ starts wrap and trial Jobs   │──▶ the registry, through the wrap Job
  └───┬──────────────────────────┘
      │ ax/ objects, proofs, runs on demand
      ▼
  tenir-runs-<team>: CronJob ──▶ run driver Job ──▶ AX (ax-system)
                                                     │ each task is an actor
                                                     ▼
                                   Agent Substrate (ate-system) and the worker pool
                                   (tenir-workers): the agent runs in a gVisor sandbox
                                                     │ egress gateway: named HTTPS hosts only,
                                                     ▼ the credential added outside the sandbox
                                   the hosts the workload may reach
```

| From | To | What | As |
| --- | --- | --- | --- |
| A person's CLI | GitHub | Opens pull requests, approves, merges | The person, signed in with `tenir login` through the `tenir` GitHub App's device flow |
| A person's CLI | Keeper | `status`, `run`, `runs`, through a port-forward to port 8080 | Anyone who may port-forward into `tenir-system` |
| GitHub | Gate workflow | Runs it when a pull request opens, moves or changes its base, when the default branch moves, every six hours, and by hand | GitHub Actions |
| Gate workflow | GitHub | Posts `tenir/verify` on the pull request's head commit | The `tenir-verify` app |
| Keeper | GitHub | Clones the record, pushes branches, opens pull requests, comments, merges its own pull requests once `tenir/verify` from the `tenir-verify` app has passed | The `tenir` GitHub App, as the charter's `bot` |
| Argo CD | GitHub, then the cluster | Reads the default branch and applies `system/` and `apps/` | Argo CD's own account, with the repository credentials ops gave it |
| Keeper | Kubernetes API | Reads the cluster; writes Jobs, CronJobs, ConfigMaps and its lease in `tenir-system`; creates run Jobs in `tenir-runs-<team>` | Service account `tenir-keeper` |
| Keeper | Argo CD | Reads whether an application is synced and healthy at a revision | `tenir-keeper`, read-only |
| Keeper | AX | Creates and deletes gateways and workspaces from `ax/`, runs the canary task and scenario runs, deletes tasks that killed runs left behind | A pod labelled as an AX client; AX checks nothing else |
| Keeper | Agent Substrate's router | Runs a scenario's check command inside a scenario's task | Its pod certificate, which the router lists |
| Engine pod | Keeper, port 8081 | Fetches its evidence and posts its answer | A token valid for that job only |
| Engine pod | The model | One HTTPS endpoint, OpenAI-compatible | The model key from the Secret `tenir-engine-model` |
| Run driver | AX | Creates, resumes and deletes its task | A pod labelled as an AX client |
| Run driver | Kubernetes API | Reads the worker pool's logs, writes its result onto its own Job | Service account `tenir-run-driver` of its team |
| AX | Agent Substrate | Creates each team's atespace and its actors | AX's server, a global owner of Agent Substrate |
| The agent | The hosts its reach names | HTTPS only, through the egress gateway | No credential of its own |

## How a change flows

Every change follows the same path: a pull request, the gate, a merge, an apply, checks, and a changelog entry. Three cases show it.

### A platform need

The first accepted workload needs Agent Substrate, a worker pool and AX, and Argo CD when the cluster has no GitOps engine. The keeper's planner compares what the charter and the accepted workloads need with `platform.yaml`, and plans each missing component as a change: its pack's steps, in order.

1. The keeper opens the first step as a pull request in its own name. It changes `platform.yaml` (the component and the step under way), the generated files the step renders, and the change's changelog entry.
2. The gate judges it. A step whose class the charter gives `alone` passes; one whose class is `ask` waits for ops to approve; one whose undo kind is `none` always waits for ops.
3. Once `tenir/verify` has passed, the keeper merges it.
4. Argo CD applies the merged revision. The keeper waits until Argo CD reports the application synced and healthy at that revision, for at most 30 minutes from the step's start.
5. The keeper runs the step's checks and any action the step names, such as waiting for runs to end or wrapping images again, and records each check with its evidence in the changelog entry.
6. If every check passed, the keeper opens the next step, or the pull request that closes the change with the outcome `done`. If one failed, it undoes the step (below).

A fresh platform is built this way, component by component in the order their packs need: Argo CD when there is none; then Agent Substrate in three steps (the installer's account, the install through upstream's installer, and Agent Substrate's access policy); the worker pool; and AX in two steps (its database, then its server, whose checks include a canary task that runs a command in a sandbox).

### A declaration

1. A team member runs `tenir declare`, which opens a pull request in their name with a minimal workload file.
2. The keeper picks it up. It checks that the author is on the team, comments with a mark so that it picks the declaration up once, and starts a wrap Job in `tenir-system`. The wrap Job inspects the image, appends AX's runner and pushes the result to the charter's registry.
3. The keeper starts the trial: the run driver, in `tenir-system`, runs the wrapped image once under the charter's draft allocation, with the hosts the declaration names and no credential.
4. The keeper completes the workload file from the trial and the image's labels, pushes it onto the declaration's pull request, and posts the card. With a model key, an engine job words it.
5. The person reads it, edits it if they like, and runs `tenir accept`. The gate checks that they are on the team and that the workload fits the charter; what goes beyond the team's share or reach waits for ops. The pull request merges.
6. The keeper places the workload: a change of its own that wraps the image again (the same digest as the trial's) and adds the workload to `platform.yaml` with everything that renders from it. The gate checks that what is placed is what was accepted, that the wrapped image is the original plus exactly the runner layer, and that every generated file is what its sources render to. A new team's first placement waits for ops, unless the charter says `team: alone`.
7. After the merge, Argo CD applies the team's namespace, quota and accounts under `system/`, and the workload's CronJob under `apps/`. The keeper creates the workload's gateway and workspace in AX from `ax/`.
8. Once both applications are synced and healthy, the keeper proves the workload: it runs each scenario the stated number of times. It records the result in a changelog entry of its own, which it merges alone. If the scenarios pass at the required rate, the workload is kept.

### A run

1. The workload's CronJob in `tenir-runs-<team>` starts a Job on schedule, or the keeper creates one from the CronJob when someone runs `tenir run`.
2. The run driver reads the task template from its ConfigMap and asks AX for a task under a name of its own. AX creates the task as an Agent Substrate actor in the team's atespace, with the workload's gateway, and the run driver resumes it.
3. Agent Substrate places the actor on a worker of the pool and starts the wrapped image in a gVisor sandbox. AX's runner runs the image's command.
4. The run driver follows the worker pool's log for the task's lines, up to the runner's exit record. It then deletes the task, waits for the actor's last usage record, and writes the result onto its own Job. The Job's deadline is the workload's `finishWithin`, plus two minutes for this.
5. On its next tick, the keeper reads the result and checks the run. A run that broke its promise leads to a repair or a decision, and the team's webhook hears about it.

## How a failed step is undone

A step fails when one of its checks fails, or when Argo CD has not reported it synced and healthy within 30 minutes of its start. The keeper then records the failed checks with their evidence and acts by the step's undo kind.

| Undo kind | What the keeper does |
| --- | --- |
| `revert` | In an install, it takes the component out of `platform.yaml`. In a removal, it leaves the component as it was. In an upgrade whose steps all undo by revert, such as AX's, it brings the whole cluster tree back, file by file, to how it was committed at the commit the change began from. The gate accepts that revert only because the tree equals that commit's byte for byte, since a release renders only its own versions. |
| `restore` or `none` | The release cannot render a restore, so the change stays where it is. |

In both cases the keeper opens one decision for ops in the same pull request, with two options: try the step again, or leave the component out (or keep it at its version, or keep it installed). With a model key, an engine job may also propose a local patch, as a pull request for ops that Tenir never merges itself. Until ops answer, the change is held back, and nothing else moves the component.

A failing workload is handled the same way, inside the charter's authority. The keeper first finds where the failure started: its own last change, the platform, the workload, its reach, or something outside such as the model provider. Then it repairs what it may repair alone: it reverts its own last change when that change undoes by revert, raises the workload's memory limit inside the team's allocation when a run ended near it and the charter lets Tenir resize alone, or runs the workload again, twice at most for one cause. Each repair is a changelog entry, and each run is repaired once. What it may not repair alone becomes one decision for the crew that owns it.

**When Tenir moves itself** to a newer release, the first step, rendered by the release that runs, changes only the keeper's image. The keeper's Deployment rolls with one pod more and none fewer, so the old keeper stays up, holding the lease, until the new one is ready. The new keeper continues the change from its changelog entry and renders the rest of its own pack. If the new image never becomes ready, the step fails its checks after its time to apply, and the old keeper reverts it.

## How the keeper decides what to do

The keeper ticks every 30 seconds. One keeper acts at a time: it holds a Lease in `tenir-system`, and another keeper waits on standby. Each tick takes one look at the record and at most one step, in this order:

1. Read the record at the head of the default branch. If a file in it is invalid, stop until it is fixed.
2. Observe: work out each workload's state, check the latest runs, find where each failure started, and tell a crew when one of its workloads has become unmet.
3. If the record has no charter for this cluster, stop. If the charter is held, stop.
4. If a generated file on the default branch differs from what its sources render to, open a decision for ops: adopt the edit as a local patch, or put the file back.
5. Bring AX's gateways and workspaces to what `ax/` holds, and delete the tasks that killed runs left behind.
6. Pick up new declarations, and move each trial and draft one step.
7. If one of Tenir's pull requests on `platform.yaml` is open, merge it when the gate has passed, and otherwise wait. Nothing else on the platform moves while it waits.
8. If a component's change is under way, move it on by one step, unless a decision holds it back. While a decision holds it back, the keeper still proves workloads and makes the repairs and decisions that touch no platform file.
9. Otherwise, start the next planned change of a component, unless a decision, a declined pull request or ops' answer holds it back.
10. With nothing to plan: move Tenir to a newer release if one exists, place accepted workloads, prove placed workloads that have no proof, switch to a proven new version, pause or resume workloads by their decisions, repair, and retire drafts whose time is up.

The keeper has no state of its own. Which step is under way is in `platform.yaml`, what each step proved is in its changelog entry, and the open pull requests are on GitHub, so a keeper that restarts picks up where the last one stopped. A tick has two hours at most, every network call has its own time limit, and `/healthz` answers 503 once no tick has ended for longer than a tick may take.

### The keeper's endpoints

| Port | Path | What it serves |
| --- | --- | --- |
| 8080 | `/healthz` | 200 while ticks end, 503 with the reason when they stop |
| 8080 | `/metrics` | Prometheus text format |
| 8080 | `/status` | The last tick, the platform's components and the workloads' states, through the secret filter |
| 8080 | `/workloads`, `/workloads/<team>/<name>` | Workloads with their cards, states and decisions; one workload with its recent runs |
| 8080 | `/platform`, `/decisions`, `/changelog`, `/changes` | The components, open decisions, recent changelog entries and open pull requests |
| 8080 | `/runs/<team>/<name>` | `GET` lists the recent runs; `POST` starts one |
| 8081 | `/engine/jobs/<id>` | An engine pod's evidence and answer, with that job's token |

`tenir status`, `tenir run` and `tenir runs` use port 8080 through a port-forward, such as `kubectl -n tenir-system port-forward svc/tenir-keeper 8080`.

## Namespaces

| Namespace | What lives there |
| --- | --- |
| `tenir-system` | The keeper, its settings and Secrets, and the wrap, trial and engine Jobs. Pod Security level `restricted`. |
| `tenir-runs-<team>` | One per team: its quota, the run driver's account, the workloads' task templates and CronJobs, the run Jobs, and the team's credentials. Pod Security level `restricted`. |
| `tenir-workers` | The worker pool. |
| `tenir-install` | Agent Substrate's install, upgrade and access-policy Jobs, and the account they run under. |
| `ate-system` | Agent Substrate's control plane, router, egress gateway and credential provider. |
| `ax-system` | AX's server and its PostgreSQL. |
| `argocd` | Argo CD, when Tenir installed it. |

## The crates

Tenir is one Rust workspace. The charter is decided in one place, the generated tree is rendered in one place, and each outside system is reached through an adapter of its own.

| Crate | What it holds |
| --- | --- |
| `tenir` | The `tenir` binary: every command, including the entry points of the keeper, the run driver and the engine job, which run inside the cluster. |
| `tenir-keeper` | The keeper: the tick, the planner, the step executor, trials, drafts, placement, proofs, run checks, diagnosis, repairs, decisions, notifications and its endpoints. The run driver's logic lives here too. |
| `tenir-charter` | The only place that decides what the charter allows: changes, their classes and the verdict. The keeper and the gate both call it. |
| `tenir-record` | The shape of every record file, its validation, and the JSON schemas generated from it. |
| `tenir-packs` | The packs a release carries, the only renderer of the generated tree, and the gate's single judging function. |
| `tenir-api` | What a person may do, checked against the charter before any pull request opens, and carried out in their name. |
| `tenir-githost` | The Git host adapter: GitHub, and a local host for tests and the suite. |
| `tenir-cluster` | Access to Kubernetes: reading, the narrow writer, Jobs, the lease, preflight's collectors, and the GitOps adapter for Argo CD. |
| `tenir-substrate` | The Agent Substrate adapter: the installer's settings, worker pools, actors' log lines and exit records, and usage records. |
| `tenir-ax` | The AX adapter: gateways, workspaces and tasks over AX's gRPC API. |
| `tenir-oci` | Registries and images: the registry probe, image inspection, the wrap and its check, and finding newer releases. |
| `tenir-engine` | The engine's four jobs: typed evidence in, a validated document out. |
| `tenir-secrets` | The secret filter, built on Stakpak's detection and gitleaks' rules. |

The end-to-end suite, under `suite/`, is a member of the same workspace. [Development](contributing/development.md) says how to build and test it.

## What is not built yet

- Agents that serve requests and stay reachable. Today every workload is a task that finishes.
- A command that proposes a new version or a changed target of a workload. Today you edit the workload file in a pull request.
- Scenario runs on a schedule, and a new proof when a scenario changes.
- Git hosts other than GitHub, and GitOps engines other than Argo CD.
- A web console.

The [roadmap](../ROADMAP.md) says what comes next.
