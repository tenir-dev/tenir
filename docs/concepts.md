# Concepts

This page explains the words Tenir uses, in the order you meet them. It is for anyone new to Tenir: read it before the [quickstart](quickstart.md). [Architecture](architecture.md) shows how the parts fit together, and the [security model](security-model.md) says who may do what.

## Tenir in short

Tenir keeps an AI platform working on a Kubernetes cluster, for a team's agents. A team points Tenir at a container image that holds an agent. Tenir builds what the agent needs on the cluster ([gVisor](https://gvisor.dev/), [Agent Substrate](https://github.com/agent-substrate/substrate) and [AX](https://github.com/google/ax)), runs the agent, and keeps the platform and the agent working as they change.

Tenir changes nothing behind anyone's back. Every change it makes is a pull request to a Git repository, and a check judges each pull request against rules that the cluster's operators wrote.

Tenir runs two kinds of workload: a **task**, an agent that works toward a goal in a sandbox and then finishes, and an **agent** (`type: agent`), an image that serves HTTP, with one Agent Substrate actor for each caller's session, reached through the door. Tenir does not yet run models.

## Crews and teams

People work with Tenir in two crews.

| Crew | Who | What they do with Tenir |
| --- | --- | --- |
| **Ops** | Platform, DevOps and SRE engineers | Own the cluster. They write the charter, which says how far Tenir may go. |
| **The AI crew** | Data scientists, ML and AI engineers | Bring workloads and say what "working" means for each one. |

The AI crew is split into **teams**, such as `growth` and `claims`. A team owns its workloads and has its own share of the cluster. When these pages say "a crew", they mean ops or one team.

People are named by their GitHub login. One person can be in ops and on a team at once.

## The record repository

The **record** is a Git repository that you own, such as `acme/record`. It holds everything Tenir knows and everything it has done. Tenir keeps no database: the record and the cluster are the only state, and whatever the keeper holds in memory it rebuilds from them.

```text
charter/<cluster>.yaml                            the charter, written by ops
workloads/<team>/<name>/workload.yaml             a workload, written by its team and drafted by Tenir
workloads/<team>/<name>/scenarios/<scenario>/     its scenarios, and the files each one starts with
decisions/<id>.yaml                               questions, opened by Tenir and answered by one crew
changelog/<cluster>/<entry>.yaml                  every change Tenir made, with its evidence
platform/<cluster>/platform.yaml                  what Tenir assembled: components, versions, placed workloads
platform/<cluster>/system/                        generated: shared components, applied with cluster-wide rights
platform/<cluster>/serving/                       generated: what models run on, only where a platform serves them
platform/<cluster>/models/                        generated: each model's own objects, namespaced only
platform/<cluster>/apps/                          generated: each workload's own objects, namespaced only
platform/<cluster>/ax/                            generated: AX's objects, which the keeper applies
platform/<cluster>/patches/                       local patches that ops approved
platform/<cluster>/REBUILD.md                     generated: how to rebuild the platform by hand
.github/workflows/tenir-verify.yml                the gate's workflow, owned by ops
CODEOWNERS                                        owned by ops
README.md                                         free text
```

`tenir init` writes the starting files. Nobody edits `platform/` by hand: Tenir renders it from the other files, and people change it through the charter instead. Live status, such as whether a run is going, is not stored in Git; it comes from the cluster.

The [record reference](reference/record.md) describes every field of every file.

## The keeper

The **keeper** is Tenir's long-running process. It runs as one Deployment in the namespace `tenir-system` of the cluster it keeps. Every 30 seconds it reads the record, looks at the cluster, and takes at most one step toward what the record asks: it opens a pull request, merges one that has passed, runs a check, or opens a decision.

The keeper writes only in its own namespace, and starts runs in the teams' runs namespaces. Every other change reaches the cluster as a merged commit that the GitOps engine applies. [Architecture](architecture/06-runtime-view.md#how-the-keeper-decides-what-to-do) says what the keeper does on each tick.

## The gate

The **gate** is a required check on the record repository, named `tenir/verify`. On every pull request a GitHub Actions workflow runs `tenir verify`, and a GitHub App of its own, `tenir-verify`, posts the result. The keeper does not hold that app's key.

The gate runs on GitHub's own runners, and needs no paid plan. The keeper also judges each commit on `main` with the gate's own judgement, and applies only the commits that passed, so the gate binds on every account. A GitHub ruleset adds GitHub's enforcement where the plan allows one.

The gate judges a pull request with the charter as it stands on the default branch, never as the pull request changes it. It passes the pull request when the charter lets it merge as it is. Otherwise it names who still has to approve, or it refuses. The [security model](security-model.md#what-the-gate-enforces) lists its rules, and [setting up the gate](guides/gate-setup.md) says how to install it.

## The charter

The **charter** holds the limits of one cluster. Ops write it, at `charter/<cluster>.yaml`. A cluster needs a charter before any workload can be accepted on it, and today a record holds exactly one charter.

```yaml
kind: Charter
version: v1alpha1
cluster: lab
state: active
bot: tenir[bot]
people:
  ops: [avery]
  teams:
    growth: [alice, bob]
    claims: [carol]
mayRun:
  - { type: task, sandbox: gvisor }
allocations:
  growth: { cpu: "4", memory: 8Gi, atOnce: 3 }
  claims: { cpu: "2", memory: 4Gi, atOnce: 1 }
  draft: { cpu: "1", memory: 2Gi, atOnce: 1, expiresAfter: 72h }
reach:
  growth:
    credentials: [growth-openai]
    hosts: [github.com, api.github.com]
credentials:
  growth-openai: { host: api.openai.com, env: OPENAI_API_KEY }
mustReuse:
  registry: ghcr.io/acme/agents
authority:
  workload-same-version: alone
  platform-patch: alone
  platform-upgrade: ask
  platform-install: ask
  platform-swap: ask
  platform-remove: ask
  reach: ask
  allocation: ask
  team: ask
pins:
  - { component: agent-substrate, version: v1.0.0, until: 2027-01-31, reason: stay on the release we tested }
notify:
  ops: tenir-notify-ops
  teams:
    growth: tenir-notify-growth
```

| Field | What it says |
| --- | --- |
| `cluster` | The cluster the charter governs. It names the file. |
| `state` | `active`, or `held` to stop every change Tenir makes. See [hold, pin and release](#hold-pin-and-release). |
| `bot` | The GitHub login that Tenir's pull requests come from, such as `tenir[bot]`. |
| `people.ops` | The ops crew, by GitHub login. At least one person. |
| `people.teams` | Each team of the AI crew, with its members' logins. |
| `mayRun` | The kinds of workload that may run, and in which sandbox. Each is `{ type, sandbox }`: `type` is `task` or `agent`, and the only sandbox is `gvisor`. |
| `allocations` | Each team's **allocation**, its share of the cluster: CPU, memory, and how many runs may exist at once (`atOnce`). The `draft` entry sizes trial runs and says how long a draft workload lives (`expiresAfter`). |
| `reach` | What each team's workloads may reach: credentials by name, and host names. |
| `credentials` | What each credential is: the host whose requests get it, and the header it goes in (`Authorization: Bearer …` unless it says otherwise). The value itself is a Kubernetes Secret that ops create in the team's runs namespace. The record never holds it. |
| `mustReuse` | What Tenir must reuse instead of installing its own: the GitOps engine already on the cluster, and the registry where Tenir pushes the images it wraps. |
| `authority` | For each class of change, whether Tenir may make it alone, must ask, or must never make it (below). |
| `pins` | Components that must stay at a version, optionally until a date. |
| `notify` | For ops and each team, the Secret in `tenir-system` whose `url` is the crew's webhook. Tenir posts one line and a link there when a decision opens for that crew, when a run of one of its workloads breaks a promise for a reason not yet told, when one of its drafts is about to expire, and, for ops, when the engine proposes a local patch; at no other time. |

### Authority

Every change has a **class**. The charter's `authority` table gives each class one of three values:

- **`alone`**: Tenir may make the change without anyone's approval, once its checks pass. A change that cannot be undone still goes to ops.
- **`ask`**: the crew that owns the change must approve it. For `workload-same-version` that is the workload's team; for every other class it is ops.
- **`never`**: the gate refuses the change, whoever approves it.

| Class | What it covers | Value `tenir init` writes |
| --- | --- | --- |
| `workload-same-version` | Recreating or resizing a workload inside its team's allocation | `alone` |
| `platform-patch` | A patch release of a component, or a parameter its pack marks as a patch | `alone` |
| `platform-upgrade` | A minor release, a new AX commit, anything with a data migration | `ask` |
| `platform-install` | The first install of a component | `ask` |
| `platform-swap` | Replacing one component with another, or a component's pack with another under the same name | `ask` |
| `platform-remove` | Removing a component | `ask` |
| `reach` | A host or credential beyond what the charter gives the team | `ask` |
| `allocation` | More than the team's share | `ask` |
| `team` | A team's first workload on the cluster, which brings its namespace, quota and access | `ask` |

One more class has no row: `workload-new-version`, which covers declaring a workload and changing its image, schedule, finish time or reach. It is always its team's to accept, whatever the charter says. A valid charter names every class of the table.

Two more classes are for models: `model-climb`, for a better way to run a model that serves, inside its team's GPUs, once it is proven, and `model-expose`, for a model that callers outside the cluster may reach. This release serves no model yet, so nothing uses them and `tenir init` does not write them. A charter may name them, and [an earlier release then cannot read it](guides/upgrading.md#a-charter-that-names-anything-for-models). Without them, Tenir asks.

## Workloads

A **workload** is something a team runs on the cluster, together with what Tenir must keep true about it. It is a task or an agent, which [its own section](#agents) describes. It lives at `workloads/<team>/<name>/workload.yaml`, and it names no component: what the platform is made of is Tenir's choice, inside the charter.

```yaml
kind: Workload
version: v1alpha1
type: task
team: growth
image: ghcr.io/acme/agents/release-notes@sha256:9f2c1b7e…
run: { schedule: "0 7 * * 1-5", finishWithin: 10m }
reach:
  model: growth-openai
  hosts: [api.github.com]
pass: 4 of 5
allocation: { cpu: 250m, memory: 256Mi, atOnce: 1 }
```

| Field | What it says |
| --- | --- |
| `image` | The container image. A declaration may name a tag; an accepted workload names a digest. |
| `run.schedule` | A cron schedule, in UTC. Without one, the workload runs on demand only. |
| `run.finishWithin` | The deadline of one run. |
| `reach.model` | The model credential, by name, out of those the charter gives the team: for a model outside. |
| `reach.models` | The models of this platform that the workload may call, as `team/name`. Each lists it under `serve.callers`. |
| `reach.hosts`, `reach.repositories` | The hosts it may call, and the Git repositories cloned into its workspace before it starts, over HTTPS. A workload with repositories needs `git` in its image. |
| `allocation` | What one run may use, and how many runs may exist at once, out of the team's allocation. |
| `pass` | How many runs of each scenario must pass, out of how many, such as `4 of 5`. |
| `askFirst` | What Tenir must ask the owner before changing. Tenir shows it on the workload's card, but the gate does not read it: the gate already asks the team for every change to a workload's file, except a resize that the charter lets Tenir make alone. |
| `whileOpen` | What happens while a decision about the workload is open: `keep-last-version` (the default) keeps the last accepted version running; `pause` suspends its schedule, and Tenir starts none of its runs. |

### Scenarios

A **scenario** is an example that must keep passing. It lives at `workloads/<team>/<name>/scenarios/<scenario>/scenario.yaml`, with the files it starts with under `files/` next to it.

```yaml
kind: Scenario
version: v1alpha1
goal: Write release notes for the changes in CHANGES.md
check: { output: "(?m)^## Release" }
```

A scenario has a goal, optional settings (environment variables for the run), and exactly one check:

- `exitCode`: the agent's exit code;
- `output`: a regular expression that the agent's output must match;
- `command`: a command that runs inside the sandbox after the agent has exited, and must exit with 0.

Each scenario runs as many times as its `runs` says, or as the workload's pass rule says. The workload's `pass` rule then says how many of those runs must pass.

An agent's scenario makes requests instead, and checks each answer: its HTTP status, and a regular expression its body must match. One request takes `request` and `check`; several take `steps`, and a `suspend` step between two requests suspends the session, so that the next request resumes it:

```yaml
kind: Scenario
version: v1alpha1
goal: Keep a note, and read it back after a suspend
steps:
  - request: { method: POST, path: /notes, body: '{"text":"hi"}' }
    check: { answer: { status: 201 } }
  - suspend: true
  - request: { method: GET, path: /notes }
    check: { answer: { status: 200, body: "hi" } }
```

## Agents

An **agent** is a workload of `type: agent`: an image that serves HTTP on port 80, and answers 200 on a ready path when it can take requests. Where a task's file has `run`, an agent's has `serve` and `keep`. Tenir keeps one Agent Substrate actor of it for each session, and callers in the cluster reach it through the door. [Your first agent](guides/first-agent.md) walks one from an image to its callers.

- **A session** is one caller's use of an agent, named in the header `Tenir-Session`. It is one actor, with files of its own, and it belongs to its caller: two callers that send the same name get two actors. An agent with `serve.per: tenant` keeps one actor for each **tenant** instead, named in `Tenir-Tenant`; a caller names a tenant only if the agent lists it in `serve.tenantsFrom`, and a caller that names none is its own tenant.
- **A caller** is who the agent's `serve.callers` lists: a pod's service account, `pod:<namespace>/<account>`, or a Tenir task or agent, `<team>/<name>`. The charter's `callers` names the namespaces and teams a team may list, besides its own tasks and agents. A pod calls with its projected token. An agent and a task call another agent by naming it in their `reach.agents`: the egress gateway puts a token for the calling session or run in their request, and the agent lists the caller in `serve.callers`. The suite shows both on a cluster; [the guide](guides/first-agent.md#let-a-task-or-an-agent-call-an-agent) shows how.
- **The door** is the one address callers use, `https://agents.tenir-door.svc/<team>/<agent>/`: Agent Substrate's Envoy, in the namespace `tenir-door`, which Tenir configures. It checks a caller's token, asks the team's session driver, and passes an allowed request to Agent Substrate's router.
- **The session driver** is one for each team that has an agent, in the team's runs namespace. It answers the door about each request: whether the caller may call, which session's actor serves it, and whether there is room. It creates the agent's sessions in Agent Substrate, suspends one idle for `suspendAfter`, deletes one idle for `serve.sessions.expireAfter`, ends one at its caller's request, and reverts one that crashed to its last save.
- **`atOnce` and `sessions.max`.** The allocation's `atOnce` is how many sessions of the agent run at once: when a request would resume another, the driver suspends the quietest running session to make room, and refuses the request only when none can be suspended. `serve.sessions.max` is how many sessions may exist, running or suspended, 100 unless the file says; a session past it is refused with 429.
- **What is kept across a suspend.** The files in the directories of `keep.files`, and nothing else: memory is not. A session's files are saved when it is suspended, and at least every `keep.saveEvery`; one that crashes goes back to its last save.
- **Tried before it serves.** An accepted agent is placed with its callers held out, and let in only once its trial has passed; see [Trial](#trial). Its proof, once it serves, is [below](#proof).

## From an image to a kept workload

### Declaration

A **declaration** is the first step: a team member points Tenir at an image.

```bash
tenir declare ghcr.io/acme/agents/release-notes:1.4 --team growth
```

This opens a pull request in your own name that adds a minimal `workload.yaml`. Only a member of the team may declare. Tenir answers a declaration from anyone else with a comment that says why, and does nothing more. You can also write the file by hand in a pull request; Tenir picks it up the same way.

### Wrap

Tenir's first answer to a declaration is to wrap its image. AX needs its runner inside every image it runs, so **wrapping** appends the runner to the owner's image as one extra layer, without a build, and pushes the result to the charter's registry under a new digest. It reads the image's configuration on the way: its entrypoint, command, user, architecture and labels. The keeper later checks that a wrapped image is exactly the original plus that one layer, before Argo CD may apply it.

### Trial

The **trial** is a run of the wrapped image, before anyone has accepted it, so that the draft rests on measurement. Tenir runs it once in a sandbox, with the charter's `draft` allocation, with only the hosts the declaration names, and with no credential. It measures the start time, the run time, CPU time and peak memory, and records the exit code and any host the egress gateway refused.

On a cluster that has no platform yet, the trial waits for the platform, and the first draft rests on inspecting the image alone.

An **agent's trial** runs its image once, before the card, as one session of a draft version that serves nobody. No person approves it, so it runs only where it needs nothing a person must approve: the platform for agents is built, the team has an agent placed, the charter lets Tenir place the draft version alone, and the worker pool has room for the one session. Otherwise the card says the image was not tried and why: a declaration alone asks ops for nothing, and a team's first agent is not tried before its card. The trial runs small and closed: at the charter's `draft` allocation whatever the declaration asks, with no model credential, only the declared hosts the charter already lets the team reach, and no repository or other agent. Tenir places the draft version in a change of its own, and a Job under the team's trial account calls it through the door's candidate route, as any caller would. It reads the ready path, which must answer 200 on port 80 with `PORT=80` set, and times the cold start, from the first request that reached the agent to its answer, where nothing else came between. A trial refuses an image for two things only: a ready path that answers anything but 200, and a session that never comes up within the wakeup probe's time. The declaration then says why. A slow start refuses nothing: the trial is almost always the image's first start on that worker, so its start may include the pull. The card says the start, the size it ran at beside the declared one, and, where the start comes to more than 8 seconds at the declared CPU by an estimate that counts any pull as start, that it does and what to do; the image is proposed all the same. Anything else the trial sees tells nothing, and the card says what was seen. Only a pass with a measured start is carried to a later card; otherwise the next card runs the trial again. CPU time, peak memory and refused hosts are not measured for an agent. Once the result is read, Tenir takes the draft version off again, so nothing of the trial is left for ops to approve away.

An accepted agent is **tried before it serves**, whether it was tried before its card or not, and whatever image its accepted file names: one never tried, or one changed after the card and merged by hand. Its first placement, the change that places an agent, of the same class and with the same approval, writes its entry with the mark `trying`, which the gate requires on every first placement: the entry is the accepted file, at its accepted size, with its accepted reach and model, but its file lists only the team's trial account as its caller, so the session driver refuses every other caller on every route. Once the door serves it, the keeper runs the trial's Job against it through the candidate route. The agent's own 200 lets the callers in: Tenir opens a change that takes the mark off and nothing else, and merges it alone, whatever the charter asks for a placement, since the gate checks that only the mark went. A session that never came up refuses only on a second trial in a row: the first tells nothing, since the image's first pull on a worker can take longer than the wakeup probe allows. One of the trial's two refusals keeps the agent placed and serving nobody, holding its share of the worker pool: its status says why, in the refusal's words, and so does one comment on the pull request that brought the agent's file, and ops are told once; no decision is opened, since no answer of ops' mends an image. A refusal is never for good: Tenir tries the agent again by itself once a day, counted from the first refusal its comment records (a keeper that restarts after a later refusal tries once more at once), and at once when an accepted change of it, a new image, is placed over the entry, after it ends the trial's Job. Or the workload's file is taken away, and Tenir takes the agent off at once. A trial that tells nothing is no pass: the keeper tries again at 1, 3, 7, 15 and 31 minutes after the change that placed the entry merged, then every 30, says in the status what the last trial saw and when the next runs, and tells ops from an hour after that merge, once for each run of the keeper: the times count from that merge whatever the keeper remembers, so a keeper that restarts after the hour tells them again. A change that lets the callers in merges only on main as it is, and closes when the accepted file changed meanwhile, so that the new file is placed over the entry and tried. An agent placed before this was built carries no mark, and goes on serving.

### Draft and card

The **draft** fills in what the declaration left out, and nothing else. From the trial it takes the image's digest, an allocation of one run at a time with half again the CPU and memory the run used (at least 250m and 256Mi), and a finish time of twice what the run took (at least five minutes). From the image's own labels it takes scenarios (`dev.tenir.scenario.<name>`, each a scenario's fields in YAML flow style), the pass rule (`dev.tenir.pass`) and the hosts the image calls (`dev.tenir.reach.hosts`); a host that one of the team's credentials names becomes the workload's model. With a model key, Tenir's engine also words the draft. What the owner already wrote stays as it is.

Tenir posts a **card** on the declaration's pull request: the workload as Tenir would run it, and what the gate would ask of it. The drafted files come last in the card, folded away. Tenir pushes nothing onto the pull request: `tenir accept` commits the draft in your name.

```text
release-notes · proposed
Runs:            ghcr.io/acme/agents/release-notes@sha256:9f2c… as a task, on the schedule `0 7 * * 1-5`
Keeps true:      each run finishes within 10m · its scenarios pass, 4 of 5 runs: weekly
May reach:       its model through growth-openai · api.github.com · nothing else
May use:         250m CPU, 256Mi per run, 1 at once, from the growth allocation
Asks you first:  a new image, model, tool, host or repository
While a decision is open: keep the last accepted version running
Not covered:     what it produces beyond your scenarios · token spend, which is not capped
Still to prove:  scenarios in the sandbox · the finish time, measured once
Needs ops:       nothing
Runs on:         AX task · Agent Substrate · gVisor
Measured:        ready after 4.2 s, ran 290 s, 12.0 CPU seconds, peak 160 MiB, exit code 0
Refused hosts:   none that the egress gateway logged
```

Below it, the card shows the end of the trial's log, through the secret filter.

### Acceptance

**Acceptance** is merging the declaration's pull request, with Tenir's draft committed to it in your name. You may change the file in the pull request first, or close it.

```bash
tenir accept growth/release-notes
```

`tenir accept` commits the card's drafted files that the pull request does not have yet, then approves and merges the declaration's own pull request, all in your name, once the gate has passed on it. A file you changed in the pull request after the card stays as you left it. Only the workload's team may accept. If the workload asks for more than the team has, such as a host beyond its reach or more than its allocation, or if it is the team's first workload on the cluster, the gate also waits for ops to approve.

A workload accepted with scenarios can be kept. One accepted without scenarios runs as a **draft**: on best effort, for the charter's draft period. Its owner hears once before the period ends, and then Tenir retires it, unless the owner has added scenarios.

### Placement

Accepting a workload does not yet put it on the cluster. **Placing** it does: Tenir opens a change of its own that adds the workload to `platform/<cluster>/platform.yaml`, exactly as it was accepted, with its wrapped image and its command. For an agent, the entry sits under `agents` in the same file, with its staged image, and carries the mark `trying` until its trial passes. A task's objects render from that entry: its namespace, quota and accounts under `system/`, its task template and CronJob under `apps/`, and its AX gateway under `ax/`, with a workspace when it names repositories.

An agent's file, in a ConfigMap in the team's runs namespace under `apps/`, the door's route to it and the team's session driver under `system/` render from its entry and the charter, never from the workload's file as it stands.

The gate checks that what is placed is what was accepted: the same image, schedule, finish time, allocation and reach. A later edit of the workload file waits until Tenir places it again, so the last accepted version keeps running meanwhile.

### Runs

A **run** is one execution of a task. Each run is a Kubernetes Job in the team's **runs namespace**, `tenir-runs-<team>`. The workload's CronJob starts scheduled runs; `tenir run growth/release-notes` asks the keeper for one on demand, from the same template. The runs of one workload never overlap.

The Job runs Tenir's **run driver**. It asks AX for a task from the workload's template, follows the task's lines in the worker pool's log to the line where AX's runner reports that the command ended, deletes the task, and writes the **result** onto its own Job: the exit code, the duration, CPU time, peak memory and the run's log: the last lines the task printed, then the runner's line that the command ended, at most 20 lines and 4 KiB, through the secret filter. [What a run's log holds](reference/upstream.md#what-a-runs-log-holds) says how each line reads back. A run does not need the keeper: if Tenir is removed, the CronJobs go on starting runs.

The keeper checks every run: that it finished in time, its exit code, that its memory stayed under the limit, and that no host was refused. A run that broke one of these broke its workload's promise.

### Proof

A **proof** is the scenarios run against a placed workload. Each scenario runs the stated number of times, each time in a fresh sandbox, as the workload's own task with the scenario's goal, settings and files. The evidence goes into a changelog entry of its own, `prove-<team>-<name>-<digest>`, which Tenir merges alone.

A proof belongs to one wrapped image. Tenir proves a workload when it is placed with a new image, including when an AX upgrade wraps every image again. It does not yet run proofs on a schedule, and editing a scenario does not start a new proof.

An agent is proven once its callers are let in, and again each time Tenir places it, with a new image or the same one; a new version of it is proven while it is beside the one that serves, before new sessions get it ([a new version](#a-new-version)). Editing a placed agent's scenario starts no new proof, as for a task: the last verdict stands until the next placement. Each run of each scenario is a fresh session of the version under proof, the one that serves or a new version beside it that serves nobody yet, opened through the door's candidate route by one Job in the team's runs namespace, as the team's scenario account, `tenir-scenario`, and ended once the run is over. The Job opens one session at a time: one for each run and one for the resume check. Those sessions take room from the agent's `atOnce` as any running session does, so while one runs the session driver may suspend the quietest running session, a caller's among them, to make room, or refuse a caller's new session for room when none can be suspended. One proof's Job runs at a time for the whole platform.

A check reads the agent's own answer alone. A session that crashes fails its run. Anything else that stops a run, such as the door or the session driver answering in the agent's stead, tells nothing: the run neither passes nor fails. A request other than `GET` is never sent twice once it may have reached the agent. Beside the scenarios, the proof times one resume: a fresh session is opened, suspended and called again on its ready path. A resume longer than `resumeWithin`, or a ready path that answers other than 200 after it, fails the proof; a resume that waited on anything but the session's own resume, such as a full worker pool, is not measured. A proof opens one session for each run and one for the resume check, and an agent that calls a model spends its tokens in each run's session. Once a scenario's required share can no longer pass, its other runs are not run: they would only open sessions and spend the agent's model, and the proof's entry says after how many runs it stopped.

Each run first opens its fresh session with the agent's ready path, as the trial asks it, so that its first step never meets a session still starting; a session that does not come up then is run once more in a new one, while one that does not come back after a `suspend` step fails the run. A proof's Job has two hours. Tenir counts each run at its worst: 90 seconds for its opening; for a request after a suspend, 10 seconds to reach the session, then 45 seconds and `answerWithin`; for any other request, 10 seconds and `answerWithin`; 60 seconds for each suspend; 30 for each end of a session. A proof whose runs cannot fit is refused, in the agent's status and once to its team, with what would fit: fewer runs, or an `answerWithin` of its own. The Job starts a run only when its worst still fits.

The verdict is the same entry as a task's, `prove-<team>-<agent>-<digest>`, which Tenir merges alone. A proof whose runs that told nothing leave a scenario able to go either way writes no entry: the agent's status says why, and Tenir runs the proof again after a pause that doubles from 2 minutes up to 2 hours, telling the team once when the pause reaches 2 hours. A proof that waits to run again holds no other agent's proof back. A failed proof is said to the team, and opens no decision. A `suspend` step passes when the door's suspend call answers that the session's save is in storage; any other answer, such as a session suspended already, tells nothing. A resume check that measured nothing does not make an agent unmet.

### A new version

To change a kept workload, change its file in a pull request: name a new image by digest, or a new schedule, finish time, allocation or reach. There is no `tenir` command for it yet: [your first workload](guides/first-workload.md#5-a-new-version) shows the pull request.

Once that merges, Tenir places it again. When the running version was proven, the new one is placed beside it and proven there, and Tenir switches to it when its scenarios pass. If they fail, the running version stays, and the team gets one decision: keep the last version, or use the new one anyway. A draft has no scenarios, so its new version replaces it at once.

An agent's new version is a new template: a new image, new limits, a new ready path, new kept directories or another model. An agent's sessions run on the version they started on, so Tenir never puts a new version in its place. It places the accepted file **beside** the version that serves, and the agent's file then names both templates; new sessions still get the version that serves. Tenir tries the new version through its candidate route, as it tries an agent before it first serves. Once it passes, an agent with scenarios proves the new version while it is still beside: the same proof as the version that serves gets, each run a fresh session of the new version through its candidate route, whose verdict is written under the new version's own stem by a change Tenir merges alone. Only a verdict that keeps it, of that placement and of the template it would serve with, lets Tenir give it to new sessions, in a change of its own; once it serves, that verdict keeps the agent, and no second proof runs. A charter change between the proof and the switch that renders the new version as another template means it is tried and proven again. A charter change that renders the version that serves as another template than the one its verdict ran on makes the agent unmet, `it is proven again on its new template`, until that proof passes. A new version whose scenarios fail stays beside, serving nobody, said in the agent's status and once on the pull request that brought it, and is proven again by itself a day later; a proof that decides nothing writes no verdict, and runs again after the proof's own pauses. The version that serves keeps its own verdict meanwhile. An agent with no scenario gets the new version once its trial passes. If the agent's last scenario is taken away while a new version is beside, a proof that runs ends and the new version is given to new sessions once its trial passed, since nothing is left to prove it with and waiting for a scenario that may never come would leave it beside for good. A refused version stays beside, serving nobody, said in the agent's status and on the pull request that brought it, until an accepted change is placed over it. Sessions on the earlier version stay on it, with their kept files, until they end or expire, or move to the new version at their next suspend when it is marked `moveEveryone`; once Agent Substrate holds no session on the earlier version, Tenir drops it, and its template goes. To go back, accept the earlier form again: while sessions are still on it, and while it still renders the template it served with, Tenir makes it the version new sessions get again without a new trial, and without a new proof while its verdict stands (one with none is proven once it serves), in a placement again of the charter's class for it, which merges at once only where that class merges alone. Once it was dropped, or once a charter change renders its form as another template, it is a new version like any other, tried before it serves.

While a new version is beside, and for as long as a refused one stays there, the agent's egress holds the credential of every live version's model: sessions of the version that serves can then reach the new version's model host with its credential, a model the charter already approved for this agent. When the version that serves is marked `moveEveryone`, a new version that keeps other directories is not placed beside it. A new version that is marked `moveEveryone` is placed beside and tried as any other, and is made the one new sessions get only once no live version keeps other directories. Either way, Tenir says why in the agent's status, with the ways on, and once on the owner's pull request that brought the change when it can tell which pull request that is. A resize inside the allocation is a new version too. A change of `per` or `tenantsFrom`, which every version of an agent shares, cannot be placed beside, and waits.

## Workload states

Every workload is in one of five states, which `tenir status` shows with the reason.

| State | When |
| --- | --- |
| **proposed** | Its file still misses something it needs to be accepted (an image digest, an allocation, a finish time, or a pass rule when it has scenarios), or it is not merged yet and an open pull request brings it, such as a declaration that Tenir is drafting. Nobody has accepted it. |
| **draft** | Accepted with everything but scenarios. It runs on best effort and expires. |
| **kept** | Accepted with scenarios, placed as accepted, its last proof passed, no decision about it is open, and its last run broke no promise. For an agent: its callers let in, and the latest proof of the version that serves passed, whatever a new version beside it comes to. For a model: its last proof passed, and each class of its callers got what it is promised in the last hour that could be judged. |
| **unmet** | Accepted with scenarios, and not kept: Tenir is still placing it, its scenarios have not run or have failed, a decision about it is open, or its last run broke a promise. For an agent: it is still tried before it serves, or the latest proof of the version that serves failed or has not run yet. For a model: a class of its callers does not get what it is promised, its calls could not be judged for two hours in a row since a pod of the model keeps going away or is not read, or Tenir has not been able to see what they get for an hour. |
| **retired** | Its file is gone from the record. Tenir takes a task off the platform. It does not take a placed agent that serves its callers off: its status says that its removal waits for retiring to be built, and the agent stays placed as it was accepted. An agent still tried before it serves comes off, since it never served. |

Today a kept workload shows as unmet from the moment a new version merges until Tenir switches to it, although the version that was kept goes on running.

## Packs and components

A **component** is one piece of the platform: Agent Substrate, the worker pool, the door (for a platform that has agents), AX, Argo CD (only when the cluster has no GitOps engine), and Tenir itself. `platform.yaml` lists each one with its version, its parameters, the reason it is there and the workloads that need it.

A **pack** is what Tenir knows about one component, shipped inside a Tenir release:

- the pinned version or commit, and every image by digest;
- what the component requires of a cluster, which `tenir preflight` checks;
- its parameters, each with the class and undo kind of changing it;
- its install, upgrade and remove steps, in upstream's own order, each with its class, its undo kind and its checks;
- the platform checks that say it is healthy.

One Tenir release carries one set of pins, proven together. To move a cluster to newer components, you move it to a newer Tenir release. [The pack reference](reference/packs.md) describes the format.

The **platform** is what Tenir assembled: `platform.yaml`, and the trees rendered from it and the charter.

| Tree | What it holds | Who applies it |
| --- | --- | --- |
| `system/` | Shared components, namespaces, quotas and access | The GitOps engine, with cluster-wide rights |
| `serving/` | cert-manager, KServe, the door in front of models, Prometheus and KEDA, only where a platform serves models | The GitOps engine, with the kinds and the namespaces of those five only |
| `models/` | Each model and its route through the door, on the same platforms | The GitOps engine, namespaced objects only |
| `apps/` | Each workload's task template and CronJob, in its team's runs namespace | The GitOps engine, namespaced objects only |
| `ax/` | Each workload's AX gateway, and its workspace when it names repositories | The keeper, through AX's API |

`REBUILD.md` lists the commands that rebuild the platform on an empty cluster with `kubectl` alone.

A **local patch** is a JSON Patch on one generated object, in `platform/<cluster>/patches/`. It always needs ops. Tenir proposes one when a pack's step does not fit the cluster. If someone edits a generated file on the default branch by hand, Tenir opens a decision for ops: adopt the edit as a local patch, or put the file back as it renders.

## Changes

A **change** is anything Tenir does to the platform, carried by one or more pull requests in its own name. Installing, upgrading or removing a component is a change made of **steps**, one pull request each. After a step merges, Tenir waits for the GitOps engine to apply it, runs the step's checks, records their evidence, and only then opens the next step.

The **first build** is the one change that is not a pull request per step. On a cluster that holds nothing but what `tenir install` applied, Tenir builds the whole platform in one pull request, with every install step of every component, and `platform.yaml` names the build in `build` while it is under way. The gate judges each of its steps by its own class, and it lets a build open only on such an empty cluster. Once the pull request merges, Argo CD applies the steps in their sync waves, and Tenir checks each in turn once Argo CD is past its wave, as it checks a step today. One more pull request ends the build, done or undone whole, and writes every step's evidence into the build's one changelog entry. A failure undoes the whole build: every component it added comes out, Argo CD and Tenir stay, and ops decide whether to try again. Every change after the first build is a pull request per step.

Each change and each step has a class, from the [authority](#authority) table, and an **undo kind**, which says how it is undone and so who may let Tenir make it alone:

| Undo kind | Meaning | Who may let Tenir make it alone |
| --- | --- | --- |
| `revert` | Bringing back the files as they were undoes it. | The charter. |
| `restore` | Undoing it needs a backup, such as a database dump. | The charter, through the change's class. Such changes are upgrades, which the charter `tenir init` writes sends to ops. |
| `none` | It cannot be undone. | Nobody: it always goes to ops. |

While a change is under way, `platform.yaml` says which step it is at and the full commit it began from. A step that fails its checks is undone by its undo kind; [architecture](architecture/06-runtime-view.md#how-a-failed-step-is-undone) says how. A pull request of Tenir's that a person closes without merging is a **declined** change: Tenir does not open it again. To take that back, reopen the pull request; `tenir status` names it. The close counts for the history it was made in: if `main` is moved back past the commit the pull request was made on, Tenir may open the change again.

## Decisions

A **decision** is a question that belongs to exactly one crew: ops or one team. Tenir opens it when something needs a choice it may not make alone, such as a step that failed its checks, a new version that failed its scenarios, or a run that calls a host beyond its reach.

Tenir adds a decision at `decisions/<id>.yaml` in a pull request of its own, and tells the crew. It holds the question, the options with what each costs, and the **fallback** that applies while it is open. It names its cause, so the same question is asked once. The owning crew answers it once, and takes a `leave` back only by removing the decision's file from `main` in a pull request, after which Tenir asks again if the step fails again:

```bash
tenir decide 20261122t090000-growth-release-notes-version keep-last-version
```

The answer is a pull request in your name, and counts once you merge it. The gate checks that you are in the crew that owns the decision. A change that waits for a crew's approval is the other form of decision: `tenir status` lists both.

A question can stop standing before anyone answers it. When a run was refused a host and a later run of the workload is not, for instance after ops add the host to the reach, Tenir withdraws the decision in a pull request of its own that says why. A withdrawn decision asks nothing more, and nobody answers it.

## The changelog

The **changelog** holds one entry for every change Tenir makes, at `changelog/<cluster>/<entry>.yaml`: what changed and why, the class and undo kind, the charter rule that allowed it and what that rule said, the workloads it touches, every step with its checks and their evidence, the approvals, and the outcome (`done`, `undone`, `declined` or `failed`). Repairs and proofs have entries too.

Only Tenir writes the changelog, and the gate refuses any change that rewrites or removes an entry.

## Hold, pin and release

Ops have three commands that change the charter, each in a pull request in their own name that they merge themselves. Until then nothing has changed, and the command says so first.

- **Hold** stops Tenir: `tenir hold --cluster lab` sets the charter's `state` to `held`. Once it merges, the keeper opens and merges nothing, and the gate fails every pull request from Tenir and accepts no new workload. Scheduled runs go on.
- **Release** lets Tenir go on: `tenir release --cluster lab` sets `state` back to `active`. A pull request of Tenir's that was open during the hold is built again on the default branch's head, and needs its approvals again.
- **Pin** keeps a component where it is: `tenir pin --cluster lab agent-substrate v1.0.0 --until 2027-01-31 --reason "stay on the release we tested"` adds a pin. Tenir respects it, and `tenir status` says what the pin holds back. After its `until` date, the pin no longer holds.

People pin; they do not hand-edit generated files. Every other change to the charter is a pull request that ops write and the gate judges.
