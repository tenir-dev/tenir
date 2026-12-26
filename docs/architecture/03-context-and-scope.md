# 3. Context and scope

This page draws the line around Tenir: who and what it talks to, what crosses that line, and over which channel. It is for operators deciding what Tenir needs from their network and their accounts, and for anyone reviewing what Tenir can reach. Tenir's own parts, and the links between them, are in [5. Building block view](05-building-block-view.md).

## Tenir and its neighbours

Tenir is drawn here as one box, although its parts run in three places: the `tenir` command line on a person's machine, the gate in GitHub Actions, and the keeper and its Jobs in the cluster, with the console where the charter names one. Outside that box are the people who use it, GitHub, the cluster's Kubernetes API, container registries, the model's endpoint, Slack, the crews' webhooks and the hosts a workload may reach. Inside the cluster, but outside Tenir, is the platform that Tenir installs and keeps: Argo CD, Agent Substrate, AX and gVisor.

```mermaid
flowchart TB
  accTitle: Tenir's context
  accDescr: Tenir as one box, with everything that crosses its boundary. Ops and team members give Tenir commands, read and ask in its console where the charter names one, and approve and merge on GitHub. Tenir opens, merges and judges pull requests on GitHub, reads the cluster and starts Jobs through the Kubernetes API, reads and pushes images in registries, calls the model's endpoint when one is configured, and posts to the crews' webhooks. Inside the cluster but outside Tenir is the platform Tenir installs and keeps. Argo CD reads main on GitHub and applies the record through the Kubernetes API. Tenir asks AX for gateways, workspaces and tasks, and runs commands in scenario tasks through Agent Substrate. AX makes each task an Agent Substrate actor, which runs in a gVisor sandbox and reaches only the hosts its workload may reach, through the egress gateway.

  ops([ops])
  team([a team member])
  tenir[[Tenir]]
  github[GitHub]
  registry[registries]
  model[the model's endpoint]
  webhooks[the crews' webhooks]
  slack[Slack]
  hosts[the hosts a workload may reach]

  subgraph cluster[the cluster]
    kube[Kubernetes API]
    subgraph platform[the platform Tenir installs and keeps]
      argocd{{Argo CD}}
      ax{{AX}}
      substrate{{Agent Substrate}}
      gvisor{{gVisor sandbox}}
    end
  end

  ops -->|hold, release, pin, decide| tenir
  team -->|declare, accept, decide, retire, run| tenir
  team -->|the console's pages, where the charter names one| tenir
  ops -.->|the charter, approvals| github
  team -.->|approvals| github
  tenir -->|pull requests, merges, tenir/verify| github
  tenir -->|reads; Jobs in its namespaces| kube
  tenir -->|images, release tags| registry
  tenir -->|engine jobs, when configured| model
  tenir -->|one line when a crew must act| webhooks
  team -.->|mentions| slack
  tenir -->|messages and answers, where the charter names a channel| slack
  tenir -->|gateways, workspaces, tasks| ax
  tenir -->|commands in scenario tasks| substrate
  argocd -.->|reads main| github
  argocd -.->|applies system/ and apps/| kube
  ax -.->|actors| substrate
  substrate -.->|runs each task in| gvisor
  gvisor -.->|HTTPS through the egress gateway| hosts
```

Rounded ends are people, the box with double sides is Tenir, plain boxes are systems outside it, and hexagons are the platform Tenir installs and keeps. A solid arrow is a call Tenir makes; a dashed one is a call that someone or something else makes. The [key](../architecture.md#the-diagrams) is the same for every diagram.

Tenir does not stand in the path of a run. Once a workload is placed, its schedule is a CronJob that Argo CD applied, and AX and Agent Substrate run its tasks without the keeper ([decision record 0004](../adr/0004-a-run-does-not-need-tenir.md)).

## What crosses the boundary

| Neighbour | What Tenir gives it | What Tenir gets from it |
| --- | --- | --- |
| **Ops** | Pull requests to approve, decisions to answer, the platform's state through `tenir status` and the console's pages | The charter, approvals, answers, and `hold`, `release` and `pin` |
| **A team member** | Drafts and cards on their declarations, a workload's state and runs, decisions to answer, in the CLI and the console's pages | Declarations, acceptances, answers, retirements and runs on demand, and questions in the console |
| **GitHub** | Pull requests, comments, merges, and the `tenir/verify` check | The record, approvals, people's sign-ins, and the runs of the gate's workflow |
| **The Kubernetes API** | Jobs in Tenir's own namespaces, and its lease | The state of the cluster, Argo CD's applications, and the logs Tenir reads |
| **Registries** | Wrapped images, pushed to the registry the charter names for them, `registry.wraps` | Owners' images, AX's runner layer, pack images from the charter's mirror when it names one, and the tags of Tenir's own releases |
| **The model's endpoint** | Evidence that code collected and filtered, at most 24 KiB a job | Drafts, explanations, a decision's wording and proposed patches, as typed documents that code validates |
| **Slack** | One message for each matter in the channels the charter names, changed in place, and answers in the threads where people mention Tenir | Mentions, the threads they are in, and clicks on Tenir's buttons |
| **The crews' webhooks** | One line and a link when a decision opens for the crew, a run of one of its workloads breaks a promise for a new reason, one of its drafts is about to expire, or, for ops, the engine proposes a patch | Nothing |
| **The hosts a workload may reach** | Nothing: the workload calls them, through the gateway Tenir renders for it | Nothing |

## Channels

Each row is a call that the code makes. The part that makes it is named in the first column; [5. Building block view](05-building-block-view.md) describes each part.

| From | To | What | Channel | As |
| --- | --- | --- | --- | --- |
| `tenir` CLI | GitHub | Signs a person in; opens pull requests, approves and merges | HTTPS, GitHub's API | The person, signed in with `tenir login` through the `tenir` GitHub App's device flow, or a token set on purpose with `--as` |
| `tenir` CLI | Kubernetes API | `tenir preflight` reads what the cluster offers | The Kubernetes API | The person's own kubeconfig |
| `tenir` CLI | Registries | `tenir preflight` probes the charter's registry, and with `--push` pushes a small probe image | OCI distribution, HTTPS | The person's own registry credentials |
| GitHub | Gate | Runs the gate's workflow when a pull request opens, moves, reopens, becomes ready for review or changes its base, when `main` moves, every six hours, by hand, and when the keeper asks after an approval of one of Tenir's pull requests | GitHub Actions | |
| Gate | GitHub | Reads the pull request, its reviews and the commits it needs; posts `tenir/verify` on the pull request's head commit | HTTPS and `git` | The workflow's read-only token to read; the `tenir-verify` app to post |
| Gate | Registries | Pulls Tenir's image at the release it judges with, and reads nothing else | OCI distribution, HTTPS | The workflow's token, signed in to `ghcr.io`; `TENIR_REGISTRY_AUTH`, when that token cannot read Tenir's image |
| Keeper | GitHub | Clones the record, pushes branches, opens pull requests, comments, reads checks and reviews, asks the gate's workflow to run again once one of its pull requests gains an approval, or when a run came to nothing, and merges its own pull requests once `tenir/verify` from the `tenir-verify` app has passed | HTTPS, GitHub's API and `git` | The `tenir` GitHub App, as the charter's `bot` |
| Keeper | Kubernetes API | Reads the cluster, but no Secret, and Argo CD's applications; creates, reads and deletes Jobs, and holds its lease, in `tenir-system`; creates run Jobs in `tenir-runs-<team>`; reads the egress gateway's log in `ate-system` and the worker pool's log in `tenir-workers` | The Kubernetes API | Service account `tenir-keeper` |
| Keeper | Registries | Lists the release tags of the repository its own image comes from; reads a declared image's configuration when there is no platform to try it on, and the placements' wraps when it judges a commit on `main` | OCI distribution, HTTPS | The read Secret the charter names under `registry`, mounted as `TENIR_REGISTRY_AUTH`, for the charter's registry; `--releases-auth`, else that same Secret where it covers their registry, for the release tags; else none |
| Keeper | AX | Creates and deletes gateways and workspaces: from `ax/`, and for trials; runs the canary task, trials' tasks and scenario runs; deletes the tasks that killed runs left behind | gRPC | A pod labelled as an AX client, in a namespace Tenir manages; AX checks nothing else |
| Keeper | Agent Substrate's router | Runs a scenario's check command inside the scenario's task | gRPC over mutual TLS | Its pod certificate, which the router lists |
| Keeper | The crews' webhooks | Posts one line and a link | HTTPS | The address in the Secret the charter's `notify` names |
| Engine job | The model's endpoint | Sends its evidence, and gets back its answer | HTTPS, OpenAI's API or Anthropic's Messages API | The key in the Secret that `--engine-model-secret` names |
| Wrap Job | Registries | Pulls the owner's image and AX's runner layer, and pushes the wrapped image to `registry.wraps` | OCI distribution, HTTPS | The push Secret the charter names, `registry.pushSecret` |
| Run driver, trial | AX | Creates, resumes and deletes the run's task | gRPC | A pod labelled as an AX client |
| Run driver, trial | Kubernetes API | Reads the worker pool's log, and writes the result onto its own Job | The Kubernetes API | `tenir-run-driver` of its team; `tenir-trial` for a trial |
| Slack process | Slack | Opens a socket that Slack sends mentions and clicks through; posts and changes its own messages, and reads the thread it was mentioned in | WebSocket and HTTPS, Slack's API | The team's own Slack app, with its tokens in the Secret `tenir-slack` |
| Slack process | GitHub | Signs a person in, and opens pull requests, approves and merges in their name, where the charter's `actForPeople` lets it | HTTPS, GitHub's API | The person, signed in from Slack through the `tenir` GitHub App's device flow |
| Agent | The model's endpoint | Sends a thread from Slack or the console and what it read, and gets back its answer | HTTPS, Anthropic's Messages API or OpenAI's | The key in the Secret `tenir-agent-model` |
| A person's browser | Console | Opens its pages, sends its forms and questions, and reads its pages' parts again while they stay open | HTTPS through ops' ingress, or HTTP to a port-forward on the person's own machine | A session, which an `HttpOnly` cookie names |
| Console | GitHub | Signs a person in: sends them to the `tenir` app's authorisation page, exchanges the code it gets back, and asks who they are and whether they can read the record repository. Where the charter's `console.actForPeople` lets it, opens pull requests, approves and merges in their name | HTTPS, GitHub's sign-in and API | The `tenir` GitHub App's client ID and client secret, in the Secrets `tenir-github-app` and `tenir-console`; then the person's own token |

Who holds each identity, and what it may do, is in the [security model](../security-model.md#identities).

## The platform Tenir installs and keeps

These run in the cluster, and Tenir did not write them. Tenir installs, upgrades and checks each of them through a [pack](../concepts.md#packs-and-components), and pins each one's version and images in its release.

| Component | Where it runs | What it does |
| --- | --- | --- |
| **Argo CD** | `argocd` | Applies `platform/<cluster>/system/` and `apps/` from `main`, through two projects: `tenir-system`, which may create any kind in any namespace, and `tenir-apps`, which may create only ConfigMaps and CronJobs, only in `tenir-runs-*`. On a platform with what models run on, a third project, `tenir-serving`, applies `serving/`, and where it can serve a model, a fourth, `tenir-models`, applies `models/` in the models' namespaces. Where the charter allows services, `tenir-services` applies `services/` in the namespaces of the teams' services. Tenir installs Argo CD unless the charter's `mustReuse` names the GitOps engine already there, and adds its two projects and applications either way. |
| **Agent Substrate** | `ate-system`, plus a node agent on every node | Runs every actor in a gVisor sandbox on worker pods. Its router admits only listed identities; its egress gateway enforces each actor's reach and adds credentials outside the sandbox. It is installed and upgraded by its own installer, which runs as Jobs in `tenir-install` that the record holds and Argo CD applies. |
| **Worker pool** | `tenir-workers` | The Agent Substrate worker pods that tasks run on, sized from the accepted workloads and the trial allocation. Every team's runs share it. |
| **AX** | `ax-system` | Runs a task as an Agent Substrate actor. Keeps gateways, workspaces and tasks in its own gRPC API and PostgreSQL. AX publishes no images, so Tenir's release pipeline builds them at the commit the AX pack pins. |
| **gVisor** | On every worker | The sandbox each actor runs in. Agent Substrate brings it with its worker image. |

Between them, these calls are made without Tenir:

| From | To | What | As |
| --- | --- | --- | --- |
| Argo CD | GitHub, then the cluster | Reads `main` and applies `system/` and `apps/` | Argo CD's own account, with the repository credentials ops gave it |
| AX | Agent Substrate | Creates each team's atespace and its actors | AX's server, a global owner of Agent Substrate |
| The agent | The hosts its reach names | HTTPS only, through the egress gateway | No credential of its own |
