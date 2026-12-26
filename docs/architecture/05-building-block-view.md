# 5. Building block view

This page shows the parts Tenir is made of, how they talk to each other, and the crates they are built from. It is for contributors finding their way around the code, and for operators who want to know what they are installing. What crosses Tenir's boundary is in [3. Context and scope](03-context-and-scope.md).

## Level 1: Tenir's parts

A part is one of Tenir's runnable units: a process or a Job, with the place it runs. The diagram shows the parts and the links between them. A person drives the `tenir` command line; the keeper does the work in the cluster and starts the Jobs that need a credential or a sandbox; the gate judges every pull request; the record repository holds everything they share. Where the charter names a Slack channel, the Slack process and the agent let people ask Tenir there.

```mermaid
flowchart TB
  accTitle: Tenir's parts
  accDescr: Tenir's parts and the links between them. A person gives commands to the tenir command line, which opens pull requests, approves and merges on the record repository, and asks the keeper for status and runs. The gate reads each pull request on the record repository and posts tenir/verify. The keeper opens and merges its own pull requests on the record repository. It starts wrap Jobs and reads their log, starts trials and reads their result, starts engine jobs, which fetch their evidence from it and hand back their answer, and starts runs on demand and reads every run's result. Where the charter names a Slack channel, a person mentions Tenir there; the Slack process reads the keeper's matters, asks it for runs and changes, hands a thread to the agent, and opens a person's pull requests in their own name where the charter lets it; the agent asks the keeper its read-only questions.

  person([ops or a team member])
  cli[tenir CLI]
  gate[gate]
  record[(record repository)]
  keeper[keeper]
  wrap[wrap Job]
  trial[trial]
  engine[engine job]
  driver[run driver]
  slack[Slack process]
  agent[agent]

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
  person -->|mentions, in Slack| slack
  slack -->|matters, runs, prepared changes| keeper
  slack -->|a thread to answer| agent
  agent -->|read-only questions| keeper
  slack -->|pull requests in a person's name| record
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
| **Trial** | One Job, in `tenir-system` | For a task, the run driver, running a declared image once, before anyone accepts it, under the charter's draft allocation and with no credential. |
| **Agent trial** | One Job, in the team's `tenir-runs-<team>`, as the team's account `tenir-trial` | `tenir agent-trial`: calls a draft version of an agent once through the door's candidate route with its pod's token, and prints what it saw as one line for the keeper. It runs before an agent's card, where nothing a person must approve is needed, and again once the agent is accepted, before it serves its callers. |
| **Door** | One Deployment, `door`, of two replicas, in `tenir-door`, once an agent is placed | Agent Substrate's pinned Envoy, the one address callers in the cluster use, `https://agents.tenir-door.svc`. It checks a caller's token, asks the team's session driver who may call and which actor serves the request, and passes an allowed request to Agent Substrate's router. It is configured from files that the renderer writes; Tenir's code does not sit in a request's path. |
| **Key relay** | A container of each door pod, beside Envoy | `tenir key-relay`: fetches the API server's signing keys and serves them to the door's Envoy on the pod's loopback address, and nothing else. |
| **Session driver** | One Deployment, `session-driver`, of two replicas, in each team's `tenir-runs-<team>`, from the team's first placed agent | `tenir session-driver`: answers the door about each request, and creates, suspends, reverts and ends the team's agents' sessions in Agent Substrate. One replica leads, by the Lease `tenir-session-driver`; the other waits. |
| **Wrap Job** | One Job per image, in `tenir-system` | Appends AX's runner to an owner's image and pushes the result to the charter's registry. |
| **Slack process** | One Deployment, `tenir-slack`, in `tenir-system`, once the charter names a Slack channel | Keeps one message for each of the keeper's matters in the charter's channels, answers a mention through the agent, and asks the keeper for a run or a change that someone asks for. Where the charter lets it, it opens a person's pull requests in their own name. It has no Kubernetes rights. |
| **Agent** | One Deployment, `tenir-agent`, in `tenir-system`, beside the Slack process | Answers a question from Slack with a model. It reads what the keeper sees through the keeper's read-only endpoints, after the secret filter, and changes nothing. It has no Kubernetes rights. |

Tenir's own code runs in a cluster from one image: the same `tenir` image is the keeper, the run driver of every run and trial, the agent trial, the door's key relay, every team's session driver, the engine job, the wrap Job, the Slack process, the agent, the Job that makes their tokens, AX's database password Job and the credential provider's restart Job.

### The parts that serve an agent

An agent's callers never meet the keeper. A calling pod reaches the door, the door asks the team's session driver, and the session driver works with Agent Substrate. The keeper places the pieces and checks them, and starts the agent's trial.

```mermaid
flowchart TB
  accTitle: The parts that serve an agent
  accDescr: A calling pod in the cluster sends a request with its token to the door. The door asks the team's session driver who may call and which actor serves the request, and sends an allowed request to Agent Substrate's router, which resumes the actor and passes the request to the agent. The session driver creates, suspends, reverts and ends sessions through Agent Substrate's API. The keeper places the door, the session driver and the agent from the record, reads the door's routes, and starts the agent trial, which calls the door's candidate route.

  caller[a calling pod]
  door{{door}}
  driver[session driver]
  substrate{{Agent Substrate: router, API and the actors}}
  keeper[keeper]
  trial[agent trial]

  caller -.->|request with its token| door
  door -.->|who may call, which actor| driver
  door -.->|an allowed request| substrate
  driver -->|sessions: create, suspend, revert, end| substrate
  keeper -->|starts, reads its result| trial
  trial -->|one call, on the candidate route| door
  keeper -->|reads the routes it holds| door
```

Plain boxes are Tenir's parts, hexagons the platform ([key](../architecture.md#the-diagrams)). The door is Agent Substrate's Envoy, configured by Tenir, so its calls are drawn dashed: what it does is decided by files the renderer wrote, not by Tenir's code at the time of the request.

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
| Slack process | Keeper, port 8080 | Reads the matters and a workload's runs, starts a run, prepares a change and follows it | The Slack process's token, in the Secret `tenir-slack-keeper`, for what it prepares |
| Slack process | Agent, port 8090 | Hands it a mention's thread, and gets back the answer | The token in the Secret `tenir-agent-door` |
| Agent | Keeper, port 8081 | Asks its read-only questions | The agent's token, in the Secret `tenir-agent` |
| Calling pod | Door, port 443 of the Service `agents` | A request with `Authorization: Bearer` and `Tenir-Session` or `Tenir-Tenant` | A pod's projected service account token for the door's audience |
| Door | Session driver, port 9001 | Envoy's external authorisation check, and the access log of each finished request, over gRPC with TLS | The driver's network policy admits the door's pods alone on this port |
| Door | Agent Substrate's router | An allowed request, with the header `ate-target-actor` | The door's pod identity, over mTLS |
| Session driver | Agent Substrate's API | Creates a version's template and a session's actor; suspends, reverts and ends sessions | The driver's own service account token for Agent Substrate's API |
| Keeper | Door, port 8090 | Reads which routes each pod of the door holds, before it says an agent is placed | The door's network policy admits the pods of `tenir-system` to this port |
| Agent trial | Door, on the candidate route | Calls a draft version once | The team's account `tenir-trial` |

### The keeper's endpoints

| Port | Path | What it serves |
| --- | --- | --- |
| 8080 | `/healthz` | 200 while ticks end, 503 with the reason when they stop |
| 8080 | `/metrics` | Prometheus text format: the ticks so far, and the keeper's state |
| 8080 | `/status` | The last tick, the platform's components, the workloads' states, and the pull requests of Tenir's that a person closed, each with the way back, through the secret filter |
| 8080 | `/workloads`, `/workloads/<team>/<name>` | Workloads with their cards, states and decisions; one workload with its recent runs |
| 8080 | `/platform`, `/decisions`, `/changelog`, `/changes` | The components and what the charter's pins hold back, open decisions, recent changelog entries, and every open pull request on the record with its gate |
| 8080 | `/runs/<team>/<name>` | `GET` lists the recent runs; `POST` starts one, unless a run of the workload is already going. The Slack process or the console may say who asked, and the run's Job notes it as `tenir.dev/asked-by`. |
| 8080 | `/matters` | The keeper's matters, as the Slack process and the console draw them, through the secret filter. Only with the Slack process's token or the console's; `actForPeople` is the caller's own switch in the charter. |
| 8080 | `/prepare`, `/change/<number>` | `POST` prepares a change someone asked for in Slack or in the console, as Tenir's own pull request that says who asked and where; `GET` gives that pull request's state and gate. Only with the Slack process's token or the console's. |
| 8080 | `/runs/<team>/<name>/<run>/log`, `/record` | The end of one run's log, read from the cluster when it is asked; the record's files that the console's pages show, as the last tick read them. Both through the secret filter, only with the console's token. |
| 8081 | `/engine/jobs/<id>`, `/engine/jobs/<id>/answer` | `GET` gives an engine pod its evidence; `POST` takes its answer, once, with that job's token. |
| 8081 | `/engine/look/state`, `/engine/look/objects`, `/engine/look/events`, `/engine/look/runs`, `/engine/look/record` | The agent's read-only questions, through the secret filter, with the agent's token. The port listens only when the engine or the agent is on. |

`tenir status`, `tenir run` and `tenir runs` use port 8080 through a port-forward, such as `kubectl -n tenir-system port-forward svc/tenir-keeper 8080`. Only the matters, the prepared changes, a run's log and the record ask who is calling; the other paths on port 8080 do not, and the [security model](../security-model.md#the-keeper-and-the-jobs-it-starts) says what that allows. For an upgrade from 0.5.0, whose Slack process calls them by their earlier names, `/slack/matters`, `/slack/prepare` and `/slack/change/<number>` answer it too.

## Level 2: the crates

Tenir is one Rust workspace. The charter's verdict is reached in one place, the generated tree is rendered in one place, and each outside system is reached through an adapter of its own ([decision record 0006](../adr/0006-outside-systems-through-adapters.md)).

The diagram and the list below it are generated from the workspace's manifests, and a test fails when they differ; [testing](../contributing/testing.md#generated-files) says how to write them again. An arrow points from a crate to one it depends on. An arrow that another path already implies is left out, and so are dev-dependencies, which only tests use. A box with double sides is a crate that builds a binary.

<!-- The crate diagram starts here. TENIR_UPDATE_CRATES=1 cargo test -p tenir --test crates writes it. -->

```mermaid
flowchart TB
  accTitle: The crates
  accDescr: Generated from the workspace's manifests. tenir depends on tenir-console, tenir-keeper, tenir-sessions and tenir-slack. tenir-api depends on tenir-githost and tenir-packs. tenir-charter depends on tenir-record and tenir-secrets. tenir-cluster depends on tenir-record. tenir-console depends on tenir-api and tenir-chat. tenir-engine depends on tenir-chat and tenir-secrets. tenir-githost depends on tenir-record. tenir-keeper depends on tenir-api, tenir-ax, tenir-cluster, tenir-engine, tenir-oci and tenir-substrate. tenir-packs depends on tenir-charter. tenir-sessions depends on tenir-cluster and tenir-substrate. tenir-slack depends on tenir-api and tenir-chat. tenir-suite depends on tenir-keeper and tenir-sessions.

  tenir[[tenir]]
  tenir_api[tenir-api]
  tenir_ax[tenir-ax]
  tenir_charter[tenir-charter]
  tenir_chat[tenir-chat]
  tenir_cluster[tenir-cluster]
  tenir_console[tenir-console]
  tenir_engine[tenir-engine]
  tenir_githost[tenir-githost]
  tenir_keeper[tenir-keeper]
  tenir_oci[tenir-oci]
  tenir_packs[tenir-packs]
  tenir_record[tenir-record]
  tenir_secrets[tenir-secrets]
  tenir_sessions[tenir-sessions]
  tenir_slack[tenir-slack]
  tenir_substrate[tenir-substrate]
  tenir_suite[[tenir-suite]]

  tenir --> tenir_console
  tenir --> tenir_keeper
  tenir --> tenir_sessions
  tenir --> tenir_slack
  tenir_api --> tenir_githost
  tenir_api --> tenir_packs
  tenir_charter --> tenir_record
  tenir_charter --> tenir_secrets
  tenir_cluster --> tenir_record
  tenir_console --> tenir_api
  tenir_console --> tenir_chat
  tenir_engine --> tenir_chat
  tenir_engine --> tenir_secrets
  tenir_githost --> tenir_record
  tenir_keeper --> tenir_api
  tenir_keeper --> tenir_ax
  tenir_keeper --> tenir_cluster
  tenir_keeper --> tenir_engine
  tenir_keeper --> tenir_oci
  tenir_keeper --> tenir_substrate
  tenir_packs --> tenir_charter
  tenir_sessions --> tenir_cluster
  tenir_sessions --> tenir_substrate
  tenir_slack --> tenir_api
  tenir_slack --> tenir_chat
  tenir_suite --> tenir_keeper
  tenir_suite --> tenir_sessions
```

Every direct dependency between the workspace's crates, the ones the diagram leaves out included:

| Crate | Depends on |
| --- | --- |
| `tenir` | `tenir-api`, `tenir-ax`, `tenir-charter`, `tenir-chat`, `tenir-cluster`, `tenir-console`, `tenir-engine`, `tenir-githost`, `tenir-keeper`, `tenir-oci`, `tenir-packs`, `tenir-record`, `tenir-secrets`, `tenir-sessions`, `tenir-slack`, `tenir-substrate` |
| `tenir-api` | `tenir-charter`, `tenir-githost`, `tenir-packs`, `tenir-record` |
| `tenir-ax` | No other crate of the workspace |
| `tenir-charter` | `tenir-record`, `tenir-secrets` |
| `tenir-chat` | No other crate of the workspace |
| `tenir-cluster` | `tenir-record` |
| `tenir-console` | `tenir-api`, `tenir-chat`, `tenir-githost`, `tenir-record` |
| `tenir-engine` | `tenir-chat`, `tenir-secrets` |
| `tenir-githost` | `tenir-record` |
| `tenir-keeper` | `tenir-api`, `tenir-ax`, `tenir-charter`, `tenir-chat`, `tenir-cluster`, `tenir-engine`, `tenir-githost`, `tenir-oci`, `tenir-packs`, `tenir-record`, `tenir-secrets`, `tenir-substrate` |
| `tenir-oci` | No other crate of the workspace |
| `tenir-packs` | `tenir-charter`, `tenir-record` |
| `tenir-record` | No other crate of the workspace |
| `tenir-secrets` | No other crate of the workspace |
| `tenir-sessions` | `tenir-cluster`, `tenir-record`, `tenir-substrate` |
| `tenir-slack` | `tenir-api`, `tenir-chat`, `tenir-githost`, `tenir-record` |
| `tenir-substrate` | No other crate of the workspace |
| `tenir-suite` | `tenir-ax`, `tenir-charter`, `tenir-cluster`, `tenir-engine`, `tenir-githost`, `tenir-keeper`, `tenir-packs`, `tenir-record`, `tenir-secrets`, `tenir-sessions`, `tenir-substrate` |

<!-- The crate diagram ends here. -->

What each crate holds:

| Crate | What it holds |
| --- | --- |
| `tenir` | The `tenir` binary: every command, including the entry points of the keeper, the run driver, the session driver, the engine job, the Slack process and the agent, which run inside the cluster, and of the Jobs that create a Secret and restart a Deployment. |
| `tenir-keeper` | The keeper: the tick, the planner, the step executor, adoption, trials, drafts, placement, proofs, run checks, diagnosis, repairs, decisions, notifications, the matters a channel shows, what Slack asks it to prepare, its own moves, and its endpoints, the agent's read-only ones among them. The run driver's logic lives here too. |
| `tenir-charter` | Decides what the charter allows a change: the changes between two revisions, their classes and the verdict, what a placement must match, and the commit a change began from. The gate calls it, and so does the keeper when a card says what the gate would ask. The keeper reads a few rules from the charter itself: who is on a team, the pins, and whether the charter is held. |
| `tenir-record` | The shape of every record file, its validation, reading a record from Git, and the JSON schemas generated from it. |
| `tenir-packs` | The packs a release carries, preflight's judgement of a cluster against them, the worker pool's size, the only renderer of the generated tree and of `REBUILD.md`, and the gate's single judging function. |
| `tenir-api` | What a person may do, carried out in their name. Before any pull request opens, it checks that the person is in the crew the charter names for the action; the gate judges the rest. |
| `tenir-githost` | The Git host adapter: GitHub, and a local host for tests and the suite. Pull requests, the gate's check, approvals and merges, in Tenir's name or a person's, and `git` itself. |
| `tenir-cluster` | Access to Kubernetes: reading, the narrow writer, which writes only Jobs and the lease and only in `tenir-system` and `tenir-runs-*`, preflight's collectors, and the GitOps adapter for Argo CD. Also the two small writes that Jobs make under their own accounts: a Secret created when missing, and a Deployment restarted. |
| `tenir-substrate` | The Agent Substrate adapter: the installer's settings, worker pools, actors' log lines and exit records, usage records, commands run inside a task through the router, and a client of its control API (templates, actors, egress policies, suspend, resume, revert) with a fake server for tests. |
| `tenir-sessions` | The session driver's core: the names of actors, the agents' ConfigMaps and their files, the one conversion of a file's templates and egress rules to Substrate's messages, the lease that lets one of two replicas act, and creating, suspending, reverting and moving a team's sessions in Substrate. It keeps nothing of its own. |
| `tenir-ax` | The AX adapter: gateways, workspaces and tasks over AX's gRPC API. |
| `tenir-oci` | Registries and images: the registry probe, image inspection, the wrap and its check, and finding newer releases. |
| `tenir-engine` | The engine's four jobs: typed evidence in, a validated document out. Also the agent's answer to a question from Slack, with tools that only read. |
| `tenir-chat` | What the keeper, the agent, the Slack process and the console say to each other: the matters a channel or a page shows, a question, an answer with its sources, and a request someone makes. None of them holds another's credential. |
| `tenir-console` | Tenir's console: its server, "Sign in with GitHub" through the team's own `tenir` app, the sessions in memory, what the pages read of the keeper, the pages, their stylesheet and their one script, and what it does in a signed-in person's name, where the charter lets it, through the actions of `tenir-api`. It keeps no copy of what it shows and holds no key of Tenir's, no model key and no Slack token. |
| `tenir-slack` | Tenir in Slack: the calls to Slack with the team's own app, the socket that Slack sends mentions and clicks through, Tenir's messages and their escaping, the ledger of what it posted, and what is done in a person's name. It reaches no cluster and holds no model key. |
| `tenir-secrets` | The secret filter, built on Stakpak's detection and gitleaks' rules. |

The end-to-end suite, under `suite/`, is a member of the same workspace. [Development](../contributing/development.md) says how to build and test it.
