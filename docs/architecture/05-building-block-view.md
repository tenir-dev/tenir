# 5. Building block view

This page shows the parts Tenir is made of, how they talk to each other, and the crates they are built from. It is for contributors finding their way around the code, and for operators who want to know what they are installing. What crosses Tenir's boundary is in [3. Context and scope](03-context-and-scope.md).

## Level 1: Tenir's parts

A part is one of Tenir's runnable units: a process or a Job, with the place it runs. The diagram shows the parts and the links between them. A person drives the `tenir` command line; the keeper does the work in the cluster and starts the Jobs that need a credential or a sandbox; the gate judges every pull request; the record repository holds everything they share.

```mermaid
flowchart TB
  accTitle: Tenir's parts
  accDescr: Tenir's parts and the links between them. A person gives commands to the tenir command line, which opens pull requests, approves and merges on the record repository, and asks the keeper for status and runs. The gate reads each pull request on the record repository and posts tenir/verify. The keeper opens and merges its own pull requests on the record repository. It starts wrap Jobs and reads their log, starts trials and reads their result, starts engine jobs, which fetch their evidence from it and hand back their answer, and starts runs on demand and reads every run's result.

  person([ops or a team member])
  cli[tenir CLI]
  gate[gate]
  record[(record repository)]
  keeper[keeper]
  wrap[wrap Job]
  trial[trial]
  engine[engine job]
  driver[run driver]

  person -->|commands| cli
  cli -->|pull requests, approvals, merges| record
  cli -->|status, run, runs| keeper
  gate -->|reads, posts tenir/verify| record
  keeper -->|pull requests, merges| record
  keeper -->|starts, reads its log| wrap
  keeper -->|starts, reads its result| trial
  keeper -->|starts| engine
  engine -->|evidence and answer| keeper
  keeper -->|starts runs on demand, reads results| driver
```

Rounded ends are a person, plain boxes are Tenir's parts, and the cylinder is stored state; every arrow is a call Tenir's code makes ([key](../architecture.md#the-diagrams)). A scheduled run is started by its CronJob, which Kubernetes runs, not by the keeper.

| Part | Where it runs | What it does |
| --- | --- | --- |
| **`tenir` CLI** | A person's machine, and the gate's CI job | Reads a cluster (`preflight`), writes a record's starting files (`init`), prints the manifests that start Tenir (`install`). Signs a person in (`login`, `logout`, `whoami`). Carries out a person's actions (`declare`, `accept`, `decide`, `pin`, `hold`, `release`, `retire`) as pull requests in that person's own name. Asks the keeper for state and runs (`status`, `run`, `runs`). Renders a record and wraps images by hand (`render`, `wrap`, `check-wrap`). In CI it is the gate (`verify`, `follows`, `starts`). |
| **Keeper** | One Deployment, `tenir-keeper`, in `tenir-system` | Reads the record and the cluster, plans, opens and merges Tenir's pull requests, applies AX's objects, starts trials, wraps and engine jobs, proves workloads, checks runs, repairs, opens decisions and tells crews. Serves read endpoints and starts runs on demand. |
| **Gate** | GitHub Actions, in the record repository | Runs `tenir verify` on every pull request and posts `tenir/verify` as the `tenir-verify` GitHub App. |
| **Record repository** | GitHub | Holds the charter, workloads, decisions, changelog and the platform. The only durable state. |
| **Engine job** | One short-lived pod per job, in `tenir-system` | The part that calls a language model: it drafts a workload, explains a failure, words a decision or proposes a local patch. It reads evidence from the keeper and hands back a typed document, which the keeper validates. It is optional: the keeper runs it only when started with `--engine-model-secret`, which no manifest Tenir ships sets, and does everything without it. |
| **Run driver** | One Job per run, in `tenir-runs-<team>` | Creates the run's AX task, follows it to its end, deletes it and writes the result onto its own Job. It needs AX and Agent Substrate, not the keeper. |
| **Trial** | One Job, in `tenir-system` | The run driver, running a declared image once, before anyone accepts it, under the charter's draft allocation and with no credential. |
| **Wrap Job** | One Job per image, in `tenir-system` | Appends AX's runner to an owner's image and pushes the result to the charter's registry. |

Tenir's own code runs in a cluster from one image: the same `tenir` image is the keeper, the run driver of every run and trial, the engine job, the wrap Job, AX's database password Job and the credential provider's restart Job.

### How the parts talk

The links between Tenir's own parts. Every link that leaves Tenir, to GitHub, the Kubernetes API, a registry, AX or the model, is in [3. Context and scope](03-context-and-scope.md#channels).

| From | To | What | As |
| --- | --- | --- | --- |
| `tenir` CLI | Keeper | `status`, `run`, `runs`, through a port-forward to port 8080 | Anyone who reaches port 8080 of the Service `tenir-keeper`: any pod in the cluster, or anyone who may port-forward into `tenir-system` |
| Keeper | Wrap Job, trial, engine job | Creates each one as a Job in `tenir-system` | Service account `tenir-keeper` |
| Keeper | Run driver | Creates a run Job from the workload's CronJob in `tenir-runs-<team>`, when someone runs `tenir run` | `tenir-keeper`, which may create Jobs there and nothing else |
| Wrap Job | Keeper | Prints its result in its pod's log, which the keeper reads | |
| Run driver, trial | Keeper | Write the result onto their own Job, which the keeper reads on its next tick | `tenir-run-driver` of the team; `tenir-trial` |
| Engine job | Keeper, port 8081 | Fetches its evidence and posts its answer | A token valid for that job only |

### The keeper's endpoints

| Port | Path | What it serves |
| --- | --- | --- |
| 8080 | `/healthz` | 200 while ticks end, 503 with the reason when they stop |
| 8080 | `/metrics` | Prometheus text format: the ticks so far, and the keeper's state |
| 8080 | `/status` | The last tick, the platform's components and the workloads' states, through the secret filter |
| 8080 | `/workloads`, `/workloads/<team>/<name>` | Workloads with their cards, states and decisions; one workload with its recent runs |
| 8080 | `/platform`, `/decisions`, `/changelog`, `/changes` | The components and what the charter's pins hold back, open decisions, recent changelog entries, and every open pull request on the record with its gate |
| 8080 | `/runs/<team>/<name>` | `GET` lists the recent runs; `POST` starts one, unless a run of the workload is already going |
| 8081 | `/engine/jobs/<id>`, `/engine/jobs/<id>/answer` | `GET` gives an engine pod its evidence; `POST` takes its answer, once, with that job's token. The port listens only when the engine is on. |

`tenir status`, `tenir run` and `tenir runs` use port 8080 through a port-forward, such as `kubectl -n tenir-system port-forward svc/tenir-keeper 8080`. No path on port 8080 asks who is calling; the [security model](../security-model.md#the-keeper-and-the-jobs-it-starts) says what that allows.

## Level 2: the crates

Tenir is one Rust workspace. The charter's verdict is reached in one place, the generated tree is rendered in one place, and each outside system is reached through an adapter of its own ([decision record 0006](../adr/0006-outside-systems-through-adapters.md)).

The diagram and the list below it are generated from the workspace's manifests, and a test fails when they differ; [testing](../contributing/testing.md#generated-files) says how to write them again. An arrow points from a crate to one it depends on. An arrow that another path already implies is left out, and so are dev-dependencies, which only tests use. A box with double sides is a crate that builds a binary.

<!-- The crate diagram starts here. TENIR_UPDATE_CRATES=1 cargo test -p tenir --test crates writes it. -->

```mermaid
flowchart TB
  accTitle: The crates
  accDescr: Generated from the workspace's manifests. tenir depends on tenir-api and tenir-keeper. tenir-api depends on tenir-githost. tenir-charter depends on tenir-record. tenir-cluster depends on tenir-record. tenir-engine depends on tenir-secrets. tenir-githost depends on tenir-record. tenir-keeper depends on tenir-ax, tenir-cluster, tenir-engine, tenir-githost, tenir-oci, tenir-packs and tenir-substrate. tenir-packs depends on tenir-charter. tenir-suite depends on tenir-keeper.

  tenir[[tenir]]
  tenir_api[tenir-api]
  tenir_ax[tenir-ax]
  tenir_charter[tenir-charter]
  tenir_cluster[tenir-cluster]
  tenir_engine[tenir-engine]
  tenir_githost[tenir-githost]
  tenir_keeper[tenir-keeper]
  tenir_oci[tenir-oci]
  tenir_packs[tenir-packs]
  tenir_record[tenir-record]
  tenir_secrets[tenir-secrets]
  tenir_substrate[tenir-substrate]
  tenir_suite[[tenir-suite]]

  tenir --> tenir_api
  tenir --> tenir_keeper
  tenir_api --> tenir_githost
  tenir_charter --> tenir_record
  tenir_cluster --> tenir_record
  tenir_engine --> tenir_secrets
  tenir_githost --> tenir_record
  tenir_keeper --> tenir_ax
  tenir_keeper --> tenir_cluster
  tenir_keeper --> tenir_engine
  tenir_keeper --> tenir_githost
  tenir_keeper --> tenir_oci
  tenir_keeper --> tenir_packs
  tenir_keeper --> tenir_substrate
  tenir_packs --> tenir_charter
  tenir_suite --> tenir_keeper
```

Every direct dependency between the workspace's crates, the ones the diagram leaves out included:

| Crate | Depends on |
| --- | --- |
| `tenir` | `tenir-api`, `tenir-ax`, `tenir-charter`, `tenir-cluster`, `tenir-engine`, `tenir-githost`, `tenir-keeper`, `tenir-oci`, `tenir-packs`, `tenir-record` |
| `tenir-api` | `tenir-githost`, `tenir-record` |
| `tenir-ax` | No other crate of the workspace |
| `tenir-charter` | `tenir-record` |
| `tenir-cluster` | `tenir-record` |
| `tenir-engine` | `tenir-secrets` |
| `tenir-githost` | `tenir-record` |
| `tenir-keeper` | `tenir-ax`, `tenir-charter`, `tenir-cluster`, `tenir-engine`, `tenir-githost`, `tenir-oci`, `tenir-packs`, `tenir-record`, `tenir-secrets`, `tenir-substrate` |
| `tenir-oci` | No other crate of the workspace |
| `tenir-packs` | `tenir-charter`, `tenir-record` |
| `tenir-record` | No other crate of the workspace |
| `tenir-secrets` | No other crate of the workspace |
| `tenir-substrate` | No other crate of the workspace |
| `tenir-suite` | `tenir-ax`, `tenir-charter`, `tenir-cluster`, `tenir-engine`, `tenir-githost`, `tenir-keeper`, `tenir-packs`, `tenir-record`, `tenir-secrets` |

<!-- The crate diagram ends here. -->

What each crate holds:

| Crate | What it holds |
| --- | --- |
| `tenir` | The `tenir` binary: every command, including the entry points of the keeper, the run driver and the engine job, which run inside the cluster, and of the Jobs that create a Secret and restart a Deployment. |
| `tenir-keeper` | The keeper: the tick, the planner, the step executor, adoption, trials, drafts, placement, proofs, run checks, diagnosis, repairs, decisions, notifications, its own moves, and its endpoints. The run driver's logic lives here too. |
| `tenir-charter` | Decides what the charter allows a change: the changes between two revisions, their classes and the verdict, what a placement must match, and the commit a change began from. The gate calls it, and so does the keeper when a card says what the gate would ask. The keeper reads a few rules from the charter itself: who is on a team, the pins, and whether the charter is held. |
| `tenir-record` | The shape of every record file, its validation, reading a record from Git, and the JSON schemas generated from it. |
| `tenir-packs` | The packs a release carries, preflight's judgement of a cluster against them, the worker pool's size, the only renderer of the generated tree and of `REBUILD.md`, and the gate's single judging function. |
| `tenir-api` | What a person may do, carried out in their name. Before any pull request opens, it checks that the person is in the crew the charter names for the action; the gate judges the rest. |
| `tenir-githost` | The Git host adapter: GitHub, and a local host for tests and the suite. Pull requests, the gate's check, approvals and merges, in Tenir's name or a person's, and `git` itself. |
| `tenir-cluster` | Access to Kubernetes: reading, the narrow writer, which writes only Jobs and the lease and only in `tenir-system` and `tenir-runs-*`, preflight's collectors, and the GitOps adapter for Argo CD. Also the two small writes that Jobs make under their own accounts: a Secret created when missing, and a Deployment restarted. |
| `tenir-substrate` | The Agent Substrate adapter: the installer's settings, worker pools, actors' log lines and exit records, usage records, and commands run inside a task through the router. |
| `tenir-ax` | The AX adapter: gateways, workspaces and tasks over AX's gRPC API. |
| `tenir-oci` | Registries and images: the registry probe, image inspection, the wrap and its check, and finding newer releases. |
| `tenir-engine` | The engine's four jobs: typed evidence in, a validated document out. |
| `tenir-secrets` | The secret filter, built on Stakpak's detection and gitleaks' rules. |

The end-to-end suite, under `suite/`, is a member of the same workspace. [Development](../contributing/development.md) says how to build and test it.
