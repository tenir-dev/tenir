# 7. Deployment view

This page says where each of Tenir's parts runs: on a person's machine, on GitHub, and in which namespace of the cluster. It is for operators installing Tenir, and for anyone reviewing what it puts on a cluster. The [quickstart](../quickstart.md) installs all of it on a cluster of yours with `tenir onboard`, and [onboarding by hand](../guides/onboarding-by-hand.md) does it step by step.

## Level 1: from a person's machine to the cluster

Tenir runs in three places. The `tenir` command line runs on a person's machine and keeps their sign-in there. The record repository and the gate live on GitHub, with the two GitHub Apps: `tenir`, Tenir's identity, and `tenir-verify`, the gate's. Everything else runs in the cluster that Tenir keeps.

```mermaid
flowchart TB
  accTitle: Infrastructure level 1
  accDescr: A person's machine runs the tenir command line, which opens pull requests, approves and merges on the record repository on GitHub, and reaches the cluster through a port-forward and the Kubernetes API. A person's browser opens Tenir's console in the cluster, through ops' ingress or a port-forward, where the charter names one. On GitHub, Actions runs the gate in the environment tenir-verify; it reads the record repository, posts tenir/verify, and pulls Tenir's image and reads wrapped images in registries. The cluster opens Tenir's pull requests on the record repository, and pushes wrapped images and lists release tags in registries. It calls the model's endpoint for engine jobs, and posts to the crews' webhooks.

  machine[a person's machine: tenir CLI]
  browser[a person's browser: the console's pages]
  cluster[the cluster: Tenir's namespaces and the platform]
  record[(GitHub: the record repository)]
  actions[GitHub Actions: the gate, in the environment tenir-verify]
  registry[registries]
  model[the model's endpoint]
  webhooks[the crews' webhooks]

  machine -->|pull requests, approvals, merges| record
  machine -->|port-forward to the keeper, preflight| cluster
  browser -->|the console, through ops' ingress or a port-forward| cluster
  actions -->|reads, posts tenir/verify| record
  actions -->|reads images| registry
  cluster -->|pull requests| record
  cluster -->|pushes and reads images| registry
  cluster -->|engine jobs| model
  cluster -->|one line when a crew must act| webhooks
```

Plain boxes are places and services, the cylinder is the record, and every arrow is a call Tenir's code makes ([key](../architecture.md#the-diagrams)). Two more links leave the cluster without Tenir: Argo CD reads `main` from the record repository, and the workers pull every image they run from the registries.

| Place | What runs there | What it holds |
| --- | --- | --- |
| A person's machine | The `tenir` command line | The person's sign-in, in `~/.config/tenir/login.json`, readable by them alone |
| A person's browser | The console's pages and its one script, served by the console | A session's cookie, which names a session in the console's memory |
| GitHub: the record repository | Tenir's and people's pull requests | The record, and the variables `TENIR_VERIFY_APP_ID` and `TENIR_VERIFY_CLIENT_ID` |
| GitHub Actions | The gate's workflow, `tenir-verify.yml`, running Tenir's image by tag | The `tenir-verify` app's key, in the environment `tenir-verify`, which only the default branch may use |
| The cluster | The keeper and the Jobs it starts, the runs, and the platform | Tenir's Secrets, which ops create; see level 2 |
| Registries | | Tenir's image, and the images Tenir builds for its packs, under `ghcr.io/tenir-dev/`; upstream's own images; owners' images; and, in the charter's registry, the wrapped images and copies of the packs' images |

`tenir install` prints the only objects a person applies by hand: the namespace `tenir-system`, the keeper's accounts and roles, the keeper, Argo CD's projects and applications for the record, Argo CD itself when the cluster has none, and placeholders for two Secrets that ops then fill in. After that, the record holds the same objects, and Argo CD applies them. One part of the keeper waits for Agent Substrate: its certificate for Agent Substrate's router, and the router's authority, which only Agent Substrate issues. The record's keeper mounts them once Agent Substrate's install is done, and the keeper restarts with them when Argo CD applies it. [Setting up the gate](../guides/gate-setup.md) says where each key and variable goes.

## Level 2: the cluster's namespaces

Tenir writes in two namespaces of its own, `tenir-system` and one `tenir-runs-<team>` per team. The others hold the platform that Tenir installs and keeps, from the record, through Argo CD.

```mermaid
flowchart TB
  accTitle: The cluster's namespaces
  accDescr: The namespaces of a cluster Tenir keeps. In tenir-system, the keeper reads the cluster and writes its Jobs through the Kubernetes API, starts run Jobs on demand in tenir-runs for each team, asks AX in ax-system for gateways, workspaces and tasks, and runs commands in scenario tasks through Agent Substrate in ate-system. In each tenir-runs namespace, a run's driver asks AX for its task. AX makes each task an actor of Agent Substrate, and reads each team's credentials. Agent Substrate places each actor on a worker of the pool in tenir-workers. Argo CD in argocd, and Agent Substrate's installer Jobs in tenir-install, apply their objects through the Kubernetes API.

  sys[tenir-system: the keeper; wrap, trial and engine Jobs]
  api[Kubernetes API]
  runs[tenir-runs-#lt;team#gt;: CronJobs, run Jobs, the team's credentials]
  argocd{{argocd: Argo CD}}
  install{{tenir-install: Agent Substrate's installer Jobs}}
  axs{{ax-system: AX and its PostgreSQL}}
  ate{{ate-system: Agent Substrate}}
  workers{{tenir-workers: the worker pool}}

  sys -->|reads; Jobs and its lease| api
  sys -->|run Jobs on demand| runs
  sys -->|gateways, workspaces, tasks| axs
  sys -->|commands in scenario tasks| ate
  runs -->|the run's task| axs
  argocd -.->|applies system/ and apps/| api
  install -.->|installs and upgrades Agent Substrate| api
  axs -.->|actors| ate
  axs -.->|reads the team's credentials| runs
  ate -.->|places each actor on a worker| workers
```

Plain boxes are Tenir's own namespaces, hexagons the platform's; a solid arrow is a call Tenir's code makes, and a dashed one a call another system makes ([key](../architecture.md#the-diagrams)). The keeper and the run drivers also read logs through the Kubernetes API: the worker pool's, for each task's lines, and the egress gateway's, for the hosts it refused.

| Namespace | What lives there | Pod Security |
| --- | --- | --- |
| `tenir-system` | The keeper, its settings and Secrets, its lease, its Service on ports 8080 and 8081, and the wrap, trial and engine Jobs. Where the charter names them: the Slack process; the agent, with its Service on port 8090; the console, with its Service on port 8070, which ops make reachable; and the Job that makes the tokens they know each other by. | `restricted` |
| `tenir-runs-<team>` | One per team: its quota, the run driver's account, the workloads' task templates and CronJobs, the run Jobs, and the team's credentials. | `restricted` |
| `tenir-workers` | The worker pool. | None set by Tenir |
| `tenir-install` | Agent Substrate's install, upgrade, uninstall and access-policy Jobs, the account they run under, and the Job that restarts the credential provider. | None set by Tenir |
| `ate-system` | Agent Substrate's control plane, router, egress gateway and credential provider, and the backup Job of its upgrade. | Not set by Tenir |
| `ax-system` | AX's server, its PostgreSQL, and the Job that creates the database's password. | None set by Tenir |
| `argocd` | Argo CD, when Tenir installed it; in every case, Tenir's two projects and applications and the record's Secret. | None set by Tenir |

AX's tasks run in Agent Substrate's atespaces, which are not Kubernetes namespaces: one per team, `tenir-trial` for trials, and `default` for the canary task. The [security model](../security-model.md#what-runs-where-and-with-what-rights) says what each of these holds and may reach.
