# 12. Glossary

This page defines the words the architecture pages use that [concepts](../concepts.md) does not. It is for any reader of these pages who meets a word they do not know. The words of Tenir itself, such as the record, the charter, a workload, a pack, a change or a decision, are defined in concepts, and only there.

| Word | What it means here |
| --- | --- |
| **Actor** | Agent Substrate's unit of work, running in a gVisor sandbox on a worker. AX makes each task an actor. For an agent, each session is one actor, named `<agent>--<hash>`. |
| **Adoption** | Taking over a component that is already on the cluster at the version the release pins, instead of installing it again. The keeper records it as a change that is done at once, "found at adoption". |
| **Agent** | A workload of `type: agent`: an image that serves HTTP on port 80, which callers reach through the door. Tenir keeps one actor of it for each session. A task, the other kind of workload, runs and exits. |
| **Agent Substrate** | The [upstream project](https://github.com/agent-substrate/substrate) that runs actors in gVisor sandboxes on worker pods, with a router and an egress gateway. Tenir installs and keeps it. |
| **Argo CD** | The GitOps engine that applies the record's generated tree to the cluster. Tenir installs it when the charter does not name one to reuse. |
| **Atespace** | Agent Substrate's own space for actors, which is not a Kubernetes namespace. Tenir uses one per team, `tenir-trial` for trials, and `default` for the canary task. |
| **AX** | The [upstream project](https://github.com/google/ax) that runs a task as an Agent Substrate actor, and keeps gateways, workspaces and tasks. Tenir installs and keeps it. |
| **AX gateway** | What one workload's tasks may reach: HTTPS to the hosts its reach names and to its repositories' hosts, and the credential to put into requests to its model's host. Agent Substrate's egress gateway enforces it. Rendered at `platform/<cluster>/ax/gateways/<team>-<name>.yaml`. |
| **AX workspace** | What a task starts with: the Git repositories cloned before it starts. Rendered only for a workload that names repositories. |
| **Caller** | Who may call an agent: a pod's service account, `pod:<namespace>/<account>`, or a Tenir task or agent, `<team>/<name>`. The agent's file lists them. A pod calls with its token; an agent or a task that names the agent in `reach.agents` calls through the door too, and the suite shows an agent's call and a task's call on a cluster. |
| **Canary task** | A task that runs one command in a sandbox through AX. It is one of AX's install checks, and one of the platform checks. |
| **Candidate route** | The door's route to a draft version of an agent, `/<team>/<agent>/_candidate/<version>/`, which only the team's trial account and scenario account may call. A trial reaches the draft version through it. |
| **Door** | The one address callers in the cluster use to reach agents, `https://agents.tenir-door.svc`: Agent Substrate's Envoy, in `tenir-door`, configured by Tenir. It checks a caller's token, asks the team's session driver about the request, and passes an allowed request to Agent Substrate's router. |
| **Egress gateway** | Agent Substrate's component that enforces each actor's reach outside the sandbox, adds credentials, and logs the connections it refuses. |
| **Engine job** | One job of the engine, run as a short-lived pod in `tenir-system`: a draft, an explanation, a decision's wording or a proposed patch. |
| **Exit record** | The line AX's runner writes into a task's log when the task's command ends. The run driver reads a run's exit code from it. |
| **Gate case** | A folder under `fixtures/gate/`: one pull request, and the verdict `tenir verify` must reach on it. |
| **gVisor** | The [sandbox](https://gvisor.dev/) each actor runs in, which separates the agent from the worker. |
| **Key relay** | A container beside the door's Envoy that serves the API server's signing keys to it, on the pod's loopback address. It runs Tenir's image as `tenir key-relay`. |
| **Lease** | The Kubernetes Lease `tenir-keeper` in `tenir-system`. The keeper that holds it is the one that acts. |
| **Local Git host** | A Git host kept in a directory on disk, which Tenir's tests, the end-to-end suite and `--local` use in place of GitHub. |
| **Part** | One of Tenir's runnable units, with the place it runs: the command line, the keeper, the gate, an engine job, a run driver, a trial or a wrap Job. These pages say part, because container means something else on Kubernetes. |
| **Platform check** | A check of an installed component that the keeper runs on its own, besides the checks that prove a step. |
| **Router** | Agent Substrate's `atenet-router`, which admits only listed identities. The keeper runs a scenario's check command in a task through it. |
| **Runner layer** | The layer that holds AX's task runner. Wrapping appends it to an owner's image. |
| **Scenario account** | The service account `tenir-scenario` in `tenir-runs-<team>`, which a pod that proves a candidate version runs as. It calls the candidate route, and nothing else. |
| **Session** | One caller's use of an agent, named in `Tenir-Session`: one actor of Agent Substrate, with its own kept files. It is suspended when idle, resumed by the next request, and deleted after `sessions.expireAfter` without one. For an agent that serves per tenant, the actor is a tenant's instead. |
| **Session driver** | One for each team that has an agent: the Deployment `session-driver` in `tenir-runs-<team>`, running `tenir session-driver`. It answers the door about each request, and creates, suspends, reverts and ends the team's sessions. One of its two replicas leads, by a Lease. |
| **Suite** | The end-to-end suite under `suite/`, which runs the keeper against a real kind cluster through pull requests on a local Git host. |
| **Sync wave** | Argo CD's ordering mark on an object. The renderer sets it, so that a sync on an empty cluster applies a pack's steps in order. |
| **Tenant** | What an agent that serves `per: tenant` keeps one actor for. A caller names it in `Tenir-Tenant`, if the agent lists the caller in `tenantsFrom`; without one, the caller is its own tenant. |
| **Tick** | One pass of the keeper: one look at the record and the cluster, and at most one step on the platform. |
| **Trial account** | The service account `tenir-trial` in `tenir-runs-<team>`, which an agent's trial runs as. It calls a draft version on trial, through the candidate route, and nothing else. |
| **Tried before it serves** | An accepted agent that is placed with the mark `trying`: its file lists the trial account as its only caller, so none of its callers is let in until its trial has passed. |
| **Usage record** | A line that a worker writes about one actor's CPU time and peak memory. The run driver reads a run's usage from these. |
| **Worker pool** | The Agent Substrate worker pods that tasks run on, in `tenir-workers`, shared by every team. |
