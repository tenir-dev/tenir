# 5. Building block view

This page shows the parts Tenir is made of, how they talk to each other, and the crates they are built from. It is for contributors finding their way around the code, and for operators who want to know what they are installing.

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

## The keeper's endpoints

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

The end-to-end suite, under `suite/`, is a member of the same workspace. [Development](../contributing/development.md) says how to build and test it.
