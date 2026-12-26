# Your first agent

This guide takes a team from an image that serves HTTP to an agent that answers its callers. Tenir places the agent on Agent Substrate, one actor for each caller's session, and callers in the cluster reach it through Tenir's front door, the **door**. It is for a member of a team, with ops beside them for the charter and two approvals, on a record that the [quickstart](../quickstart.md) or [onboarding by hand](onboarding-by-hand.md) set up. The [concepts](../concepts.md#agents) page has the words in one place.

An agent is a second kind of workload, beside the task of [your first workload](first-workload.md). A task starts, works and exits. An agent stays: it serves requests, and Tenir keeps one copy of it for each session.

The sample here is Tenir's own, [`fixtures/agents/notes`](../../fixtures/agents/notes/): a small server that keeps notes in `/data`. The examples use team `growth`, the cluster `lab`, the registry `registry.example.com/acme` and the callers' namespace `agent-callers`; replace them with yours. The suite's scenario `agent-first` walks these steps on a real Agent Substrate, `agent-sessions` a session's life, and `agent-version` a new version, and the outputs below come from its runs.

## What you need

| What | Why |
| --- | --- |
| A record where the quickstart's platform is built and `tenir status growth/echo` says kept | The quickstart ends there. Agent Substrate, with its snapshot bucket, and the registry are set up. |
| Your GitHub login in the charter's `people.teams.growth` | Only a member of a team declares and accepts its workloads. |
| `tenir`, signed in | `tenir onboard` signed you in. |
| Someone in ops | They add agents to the charter, and approve two pull requests. |
| A tool that builds a Dockerfile | Builds the image. |
| A pod in the cluster that will call the agent | Section 5 makes one. |

Tenir copies the image into the charter's registry by its digest.

**What you see on your platform.** The cards and pull requests below are from a cluster with no platform for agents yet. A cluster that the quickstart built has Agent Substrate and the worker pool, and no door, so the first card of its first agent reads `Trial run: not tried: the platform for agents is not built as it stands:`, then what it waits for, such as the door, and that `growth` has no agent placed yet, so its session driver and its trial account are not on the cluster. The keeper opens no pull request titled `Build the platform on lab: 7 steps of 4 components`, which is the one for an empty cluster. Once an agent is accepted, the plan adds what agents need and your platform lacks, and `tenir status` says what waits.

With agents, the door's key relay and each team's session driver run Tenir's own image in `tenir-door` and in `tenir-runs-growth`, and the charter's `registry.pullSecret` must exist in both namespaces: you make it there, and Tenir copies none. [The record reference](../reference/record.md#registry) says more.

## 1. An image that serves

Tenir reads what it needs from the image, and asks you only for what it cannot read. The image must:

- Serve HTTP on **port 80**. No other port is taken.
- Answer `200` on a ready path, such as `/healthz`, once it takes requests. Agent Substrate waits for that path before it sends a request. The trial sets `PORT=80` in the environment.
- Keep what a session must keep in a directory, such as `/data`, that the image's user can write. Only the files in directories that the agent names survive a suspend. Memory does not.
- Be built for the nodes' architecture, `linux/amd64` or `linux/arm64`. Tenir copies one architecture of the image, and the card says which.

It needs no SDK of Tenir's. It does not check a caller either: the door has done that before a request reaches it, and does not pass on the caller's `Authorization` header.

The notes sample says its settings in its image, and Tenir reads them to draft the agent's file:

| In the image | What the draft takes from it |
| --- | --- |
| `EXPOSE 80` | The port. A port other than 80 is not served. |
| `HEALTHCHECK` asking an address on the machine | The ready path, as `serve.ready`. The one form of health check whose meaning Tenir knows. |
| `VOLUME /data` | The kept directory, as `keep.files`. |

Build it and push it:

```bash
podman build --platform linux/amd64 -t registry.example.com/acme/notes:1.0 fixtures/agents/notes
podman push registry.example.com/acme/notes:1.0
```

## 2. Ops: let the team run agents

The charter that `tenir init` writes lets tasks run and nothing else. Ops add two things in a pull request to `charter/<cluster>.yaml`, which the gate judges like any change to the charter: the `mayRun` entry for agents, and the `callers` the team may name. The `registry` block is already in a charter that the quickstart set up, with the Secrets it made; it is shown here so that the table below can say what it does, and only `pullSecret` may be new, where the charter names none:

```yaml
mayRun:
  - { type: task, sandbox: gvisor }
  - { type: agent, sandbox: gvisor }
callers:
  growth:
    namespaces: [agent-callers]
registry:
  wraps: registry.example.com/acme
  pushSecret: tenir-registry-push
  pullSecret: tenir-registry-pull
```

| Field | What it says |
| --- | --- |
| `mayRun` | The kinds of workload that may run. Without `type: agent`, the keeper does not place an agent and says why: "the charter does not allow agents (mayRun has no type agent)". |
| `callers` | Who the team may name as a caller of its agents, besides its own tasks and agents, which need no entry: pods in these `namespaces`, or Tenir tasks and agents of these `teams`. A caller the charter does not give the team is a change of the class `reach`, which goes to ops. |
| `registry` | Already in your charter. Where Tenir copies the agent's image: the gate refuses an agent's file that names an image outside it. `pullSecret` is the Secret that the door's key relay and the session driver pull Tenir's image with, which you make in `tenir-door` and in `tenir-runs-<team>`. |

The team's `allocations` entry is a share of the cluster, which the gate reads as totals. The team's `cpu` and `memory` must hold every workload of the team beside the others: an agent's own `allocation` (the CPU and memory of one session) times its `atOnce` (how many of its sessions run at once) must fit, with the team's other workloads, inside them. The team's `atOnce` counts task runs only: an agent's sessions are not runs. The team's `sessions` caps the sessions that all its agents may have together, running or suspended, by their `serve.sessions.max`. A change that does not fit goes to ops as an allocation change. The charter's `draft` allocation sizes the trial that comes before a card. [The record reference](../reference/record.md) has every field.

## 3. Declare it, and read the card

```bash
tenir declare registry.example.com/acme/notes:1.0 --team growth --agent \
  --caller pod:agent-callers/caller-a --caller pod:agent-callers/caller-b
```

It opens a pull request in your name, from the branch `declare/growth/notes`. The workload is named after the image's last name; `--name` gives it another, at most 40 characters for an agent, and not one that ends in `-tmpl`. `--caller` names who may call the agent: `pod:<namespace>/<account>` for a pod's service account, or `<team>/<name>` for a Tenir task or agent; [who can call an agent](#5-call-it) says how each of them calls. Repeat it for each. Tenir does not guess callers. `--dry-run` prints the file and opens nothing:

```console
$ tenir declare registry.example.com/acme/notes:1.0 --team growth --agent --caller pod:agent-callers/caller-a --dry-run
Declare growth/notes on a branch declare/growth/notes
=== workloads/growth/notes/workload.yaml
# Declared with tenir declare. Tenir drafts the rest of this file in its card on this pull request.
kind: Workload
version: v1alpha1
type: agent
team: growth
image: registry.example.com/acme/notes:1.0
serve:
  callers: ["pod:agent-callers/caller-a"]
```

On its next tick the keeper copies the image into the charter's registry by its digest, reads what the image says of itself, and posts its **card** on the pull request. Tenir pushes nothing onto your pull request. This is the card of the first agent on a cluster, from a run of the scenario:

```text
notes · proposed
Serves:          172.18.0.4:5000/tenir/notes:stage-745ae41c0f95f11c@sha256:745ae41c0f95f11ccaa7a38dadea7da970a89581ec851598efb91499dd2652fd as an agent, one copy per session,
                 at https://agents.tenir-door.svc/growth/notes/
Staged:          localhost:5001/tenir/samples/notes:suite copied into 172.18.0.4:5000/tenir by its digest, nothing added
                 for linux/amd64 alone: nodes of another architecture cannot run it
Read from image: it exposes port 80 · its health check asks /healthz, which becomes serve.ready · it declares the volume /data, which each session keeps
Called by:       pods of agent-callers/caller-a · pods of agent-callers/caller-b · nobody else
Keeps true:      each answer within 1m, or the door ends it · Agent Substrate waits for /healthz to answer 200 before it sends a request
Each session keeps: files under /data, across its suspends and a worker that drains · saved at least every 1h · after a crash, its files as of its last save, and a session never saved is refused · not memory
Suspended:       after 45s without a request · deleted with its files after 1h idle · 3 sessions at most
May reach:       nothing else
May use:         250m CPU, 256Mi per running session · 2 running at once · from the growth allocation
Trial run:       not tried: the cluster has no platform for agents yet, and an open declaration asks ops for none. …
Asks you first:  a new model, tool, host, agent or caller
Not covered:     the quality of answers · token spend · work that goes on after an answer · …
Still to prove:  that the image serves: no trial run yet, it has not run · no scenario yet · the resume time of 5s: not measured
Needs ops:       nothing
Runs on:         Agent Substrate actors · gVisor · Tenir's door
```

In that run alice had also written the sample's session settings into her declaration (`resumeWithin: 5s`, `answerWithin: 1m`, `suspendAfter: 45s`, `sessions: { max: 3, expireAfter: 1h }`) and its `allocation`; the draft keeps what she wrote. The staged image's name, with the registry's address, is the suite's.

| Line | What it says |
| --- | --- |
| `Serves` | The image as Tenir staged it, pinned by digest, how many copies there are (one for each session), and the address callers use. |
| `Staged` | Where the image was copied from and to, and the architecture it was copied for. |
| `Read from image` | What the draft took from the image: the port, the ready path, the kept directory. |
| `Called by` | The callers the agent lists, "nobody else", or that you must name callers before you accept. |
| `Keeps true` | How long one answer may take before the door ends it, and the ready path. |
| `Each session keeps` | The directories that survive a suspend, and how often a running session is saved. |
| `Suspended` | When an idle session is suspended, when an idle one is deleted with its files, and how many sessions may exist. |
| `May reach` | The model's credential, the hosts, the agents and the models of the platform it may reach, each model with its address, then "nothing else". |
| `May use` | CPU and memory for each running session, how many run at once, and from which allocation. |
| `Trial run` | What the trial saw, or why there was none. |
| `Asks you first` | What Tenir asks the team before it changes it. |
| `Not covered` | What no check covers. |
| `Still to prove` | What no trial or scenario has shown. |
| `Needs ops` | What the gate will send to ops, or "nothing". |
| `Runs on` | The platform under it. |

### The trial before the card

Tenir tries the image once before it proposes it, but only where the trial asks nothing of a person: the platform for agents is built, the team already has an agent placed, the charter lets Tenir place the trial alone, and the worker pool has room for one session. A team's first agent is none of these, so its card says `Trial run: not tried`, with the reason, as above. A later declaration, such as a second agent of the team, is tried, and its card says what the trial saw:

```text
Trial run:       tried once, as one session of a draft version through the door's candidate route, at the draft allocation of 250m CPU and 256Mi, the size a trial runs at before anyone approves it (you declared 250m CPU and 256Mi): /healthz answered 200 on port 80 with PORT=80 set (measured) · cold start 1.1 s, one sample, from the first request that reached the agent to its answer; it may include the image's pull on that worker: Tenir cannot tell the two apart · CPU time and peak memory: not measured, Agent Substrate reports none Tenir reads · hosts refused: not measured · once accepted, it is tried once more, at its accepted size, before it serves callers
```

The trial refuses an image for two things: a ready path that answers anything but `200`, and a session that never comes up within the wakeup probe's time. The declaration then says why, and the agent is not proposed. A slow start refuses nothing: a start of more than 8 seconds at the declared CPU is said on the card, and the agent is proposed all the same.

To change the draft, copy the drafted `workload.yaml` from the card onto the pull request's branch, change it there, and push. `tenir accept` commits each drafted file you have not changed since the card.

## 4. Accept it, and wait until it serves

```bash
tenir accept growth/notes
```

```text
alice: tenir accept growth/notes: committed Tenir's draft to pull request #1 in your name: workloads/growth/notes/workload.yaml
growth/notes is accepted: pull request #1 merged
```

It exits with 0 when the pull request is merged. [`tenir accept`](../reference/cli.md#tenir-accept) says the rest.

The keeper then places the agent, in pull requests of its own. On a cluster that has no platform for agents yet, the scenario's ops approve two of them. Which pull requests ask ops depends on the charter's `authority`:

| Pull request | What it holds |
| --- | --- |
| `Build the platform on lab: 7 steps of 4 components` | Agent Substrate, the worker pool and the door, besides Argo CD. No AX: an agent needs none. |
| `Place growth/notes on lab` | The agent's placement entry, its file, the actor template naming the staged image, and the team's session driver. |

The door trusts the pod tokens of one issuer, the one the cluster's API server names for service account tokens. Kubernetes names `https://kubernetes.default.svc.cluster.local`, and a door on such a cluster carries no setting for it. A managed cluster's API server often names its own: there the keeper reads it from the API server, and the door in Tenir's pull request carries it as `serviceAccountIssuer`, with a line that names it, so ops see which issuer the door will trust when the charter asks them to approve the install. If the keeper cannot read the issuer, it does not install the door, and `tenir status` of the agent says why it waits.

An approval starts no run of the gate; [running the gate again](gate-setup.md#running-the-gate-again-after-an-approval) says what to do. In the scenario, a second agent of the same team, and a change of an agent's callers, asked ops for nothing.

### The trial before it serves

A placed agent is not let serve at once. Tenir places it **to be tried before it serves**: its entry carries the mark `trying`, and its file lists the team's trial account as its only caller. While it runs, a caller the agent lists is refused:

```text
call 1 (caller-a calls notes while it is tried before it serves): GET /growth/notes/notes from caller-a: 403 in 0.074 s
```

A Job under the team's trial account calls the agent once through the door's candidate route, at its accepted size, and reads the ready path. When it passes, Tenir opens a pull request of its own, `Let the callers of growth/notes in on lab`, and merges it. It takes the mark `trying` off the entry and nothing else, so the file lists the callers again. The gate checks that only the mark goes. Nothing is asked of ops. If the trial refuses the image, the agent stays placed and serves nobody, and the keeper says why in `tenir status` and once on the declaration.

The agent serves once every pod of the door holds its route and the team's session driver has had time to read its file: the keeper waits for the driver's next two passes, 60 seconds. `tenir status growth/notes` says what it waits for, and names the door pod that lags. Once the door serves the agent, the status says so with the time the keeper saw it: in the scenario, "the door was seen to serve it at 2026-12-17T00:04:20.484012659Z". A restart of the keeper looks again and waits two passes again.

### Prove it with scenarios

An accepted agent serves with or without scenarios. With them, Tenir proves it, and says whether it is kept. A scenario of an agent is a file in the agent's folder, `workloads/growth/notes/scenarios/<name>/scenario.yaml`, added in a pull request as for a task. It makes requests to a fresh session and checks each answer: its HTTP status, which must be the one the scenario names, and optionally a regular expression that the body must match. One request takes `request` and `check`; several take `steps`, and a `suspend: true` step between two requests suspends the session, so that the next request resumes it:

```yaml
kind: Scenario
version: v1alpha1
goal: Keep a note, and read it back after a suspend
steps:
  - request: { method: POST, path: /notes, body: hello }
    check: { answer: { status: 201 } }
  - suspend: true
  - request: { method: GET, path: /notes }
    check: { answer: { status: 200, body: "hello" } }
```

A scenario ends with a request: a suspend at the end proves nothing, and the record refuses it. A scenario that judges a run, as a task's does, does not suit an agent. `runs` says how many times the scenario runs, and the workload's `pass` rule, such as `pass: 3 of 3`, says how many of those runs must pass. Without a rule, every run must pass. A scenario without `runs` runs as many times as the rule says, or once where there is no rule.

**When it runs.** Once the agent's callers are let in, and again each time Tenir places the agent, with a new image or the same one; a new version, before new sessions get it, while it is beside the version that serves ([a new version of the agent](#a-new-version-of-the-agent)). Editing a scenario of a placed agent that has been proven starts no new proof: the last verdict stands until the next placement. An agent that has no proof of its placement yet is proven once it has a scenario, so adding the first scenario to a placed agent that has none starts its proof, with no new placement. Nothing runs a proof on a cadence of the owner's.

**How it runs.** One Job in `tenir-runs-growth`, as the team's scenario account `tenir-scenario`, runs every scenario as many times as it says. Each run is a fresh session of the version under proof, the one that serves or a new version beside it before new sessions get it, reached through the door's candidate route, so a run never meets a caller's session. A run opens its session with the agent's ready path, sends its steps in order to that one session, and ends it. After the scenarios, the Job times one resume (below).

**What passes, what fails, what decides nothing.**

- A step passes when the agent's own answer has the status the scenario names and, where it names a pattern, a body that matches it. Only the agent's own answer is judged: the one the door marks as the agent's.
- A run fails when an answer is the agent's own and does not match, when the session crashes, or when the session never comes up within the wakeup probe's time. A session that never comes up at a run's start is run once more in a new fresh session first, since a worker may only have been pulling the image.
- A `suspend` step passes when the door's suspend call answers 204: the session's save is in storage. Any other answer to it, such as the 501 of a driver that does not take the call, decides nothing.
- Anything else that stops a run, such as the door or the session driver answering in the agent's stead, a request held past its time, or a pool with no room for the session, decides nothing: the run neither passes nor fails. A request other than `GET` is not sent a second time once it may have reached the agent.
- A scenario passes when as many runs passed as the rule needs. It fails when the runs that passed, with every run that decided nothing counted as a pass, still fall short of that number; its remaining runs are then not run. Between the two, when the runs that decided nothing could still make the difference, the proof decides nothing.

**The resume check.** If the agent has a ready path, the Job opens one more fresh session, suspends it, calls the ready path again and times the answer against `serve.resumeWithin`, or against 8 seconds where the file names none. The time counts only when nothing but the session's own resume came before the agent's answer; where something else did, such as a full worker pool, it is not measured and fails nobody. A resume longer than `resumeWithin`, or a ready path that answers anything but 200 after it, fails the proof.

**Kept and unmet.** The proof's verdict is the changelog entry `prove-<team>-<agent>-<digest12>` in the record (`prove-<team>-<agent>-<version>-<digest12>` for a version that was placed beside another, with the version's name without its dashes), which Tenir opens as a pull request and merges alone. The agent is **kept** while the latest proof of the placement that serves passed, and **unmet** when it failed or has not run yet. `tenir status growth/notes` shows it, in the state and the reason after it:

- `its scenarios passed at <digest12>`, with what the proof saw: kept.
- `its scenarios failed at <digest12>`, with the first failure: unmet. It is said to the team, and opens no decision: no answer of ops' mends an image.
- `its scenarios have not passed yet at <digest12>`: unmet, since no proof of this placement has ended.
- `it is proven again on its new template`: unmet. A change of the charter made the version that serves render as another template than the one its verdict ran on, so that verdict keeps nothing, and the agent reads unmet until a proof of the new template passes.
- An agent with no scenario reads `draft`: `accepted without scenarios`.

While a proof is under way, the status says `its proof runs`, or `its proof waits for the proof of <agent>` when another agent's Job is running: one proof's Job runs at a time, and a waiting proof holds no other agent's back. What an agent said goes through the secret filter before the record or the team reads it, and a reason quotes at most 80 characters of it.

**A proof that decides nothing** writes no entry. The status says `its proof told nothing of the image`, with what it saw, and the proof runs again after a pause that doubles from 2 minutes to 2 hours, the team being told once when the pause reaches 2 hours.

**Room.** A proof's sessions take room from the agent's `atOnce` like any running session. While one runs, the session driver may suspend a caller's quietest running session to make room, or refuse a caller's new session with the `503` above when none can be suspended. An agent that calls a model spends its tokens in every run's session.

**The limit.** The proof's Job may run for two hours, and Tenir plans for 118 minutes of them, keeping the last two for ending sessions. It adds up each run's worst case: the opening of the session, each request, each suspend and each end of a session, at the agent's `answerWithin`. A plan whose runs cannot fit is refused, and the agent stays unmet. The status says so, once to the team, with what would fit: at most so many runs in all at this `answerWithin`, or an `answerWithin` of its own of at most so many seconds with these runs. Lower `runs`, or `serve.answerWithin`, in a pull request.

In the scenario `agent-first`, notes has a scenario that keeps a note, suspends its session and reads the note back, with `pass: 3 of 3`: its proof shows a suspend and a measured resume, and notes is kept. In `agent-refused`, a second agent, run from the same image, has a scenario that asks a fresh session's first note to be numbered 2, which the sample never does: that agent is unmet, with the run that failed.

## 5. Call it

Callers in the cluster reach every team's agents at one address, over HTTPS:

```text
https://agents.tenir-door.svc/<team>/<agent>/<path>
```

The agent receives `<path>`. A caller proves who it is with **a pod's projected service account token for the door's audience**, `https://agents.tenir-door.svc`, in `Authorization: Bearer`. The token must live at most one hour (`expirationSeconds: 3600` or less) and be bound to a pod: a token made for an account by hand is refused. The door's certificate is signed by Agent Substrate's `servicedns.podcert.ate.dev/identity` signer, whose trust bundle a pod mounts as a `clusterTrustBundle`.

A calling pod, as the suite makes one:

```yaml
apiVersion: v1
kind: Pod
metadata: { name: caller-a, namespace: agent-callers }
spec:
  serviceAccountName: caller-a
  automountServiceAccountToken: false
  containers:
  - name: caller
    image: registry.example.com/acme/door-caller:1.0
    command: [sleep, "86400"]
    volumeMounts: [{ name: door, mountPath: /run/door, readOnly: true }]
  volumes:
  - name: door
    projected:
      sources:
      - serviceAccountToken: { audience: "https://agents.tenir-door.svc", expirationSeconds: 3600, path: token }
      - clusterTrustBundle:
          signerName: servicedns.podcert.ate.dev/identity
          labelSelector: { matchLabels: { podcert.ate.dev/canarying: live } }
          path: ca.pem
```

The image is one of yours that holds `curl`. Its service account, `caller-a` in `agent-callers`, is the caller `pod:agent-callers/caller-a` that the agent lists. From that pod, a write and a read in one session:

```bash
curl --cacert /run/door/ca.pem \
  -H "Authorization: Bearer $(cat /run/door/token)" \
  -H "Tenir-Session: s1" \
  -X POST -H "Content-Type: text/plain" --data-binary "hello" \
  https://agents.tenir-door.svc/growth/notes/notes

curl --cacert /run/door/ca.pem \
  -H "Authorization: Bearer $(cat /run/door/token)" \
  -H "Tenir-Session: s1" \
  https://agents.tenir-door.svc/growth/notes/notes
```

The first call answers `201` and the second `200` with the note. From the scenario's run, the same calls, with their times:

```text
call 2 (caller-a writes a note): POST /growth/notes/notes from caller-a: 201 in 0.142 s
call 3 (caller-a reads its notes): GET /growth/notes/notes from caller-a: 200 in 0.014 s
```

### Sessions and tenants

- **`Tenir-Session`** names a session. For an agent that serves `per: session`, the default, it is required. A session belongs to its caller: one actor for each caller and session name, so two callers that send the same name get two actors, and neither reads the other's files. A name is 1 to 64 letters, digits, `.`, `_` or `-`.
- **`Tenir-Tenant`** names a tenant, for an agent that serves `per: tenant`: one actor for each tenant, shared by every caller trusted to name it. Such an agent takes no `Tenir-Session`. A caller that names no tenant is its own tenant. A caller that names one must be in the agent's `serve.tenantsFrom`.

An agent that serves `per: session` takes no `Tenir-Tenant`, and the reverse.

A caller's own redirects are its own business: the door does not police an agent's `Location`, so a pod's client must drop `Authorization` when a redirect changes host.

Who can call an agent:

- **A pod**, with its projected token, as shown above.
- **An agent that names it in `reach.agents`.** One of its sessions calls the agent through the door. The suite shows it on a cluster: in `agent-calls-agent`, a session of one agent calls another, which answers `200` and opens a session of its own, and answers `403` once it drops the caller.
- **A task that names it in `reach.agents`.** A task's run calls the agent the same way. The suite shows it in `agent-called-by-task`: the run reads `status 200`, and `403` once the agent drops the task.

### Let a task or an agent call an agent

Two lines in two files, in this order, and one pull request may hold both:

1. In the agent's file, list the caller under `serve.callers` as `<team>/<name>`, such as `growth/caller`. The agent must be accepted already: the gate refuses a `reach.agents` entry that names an agent that is only declared. A caller of another team that the charter's `callers` does not name for the agent's team is a change of the class `reach`, and goes to ops, from the agent's side and from the caller's.
2. In the caller's file, name the agent under `reach.agents`: `reach: { agents: [growth/notes] }`. The gate refuses the change while the agent does not list the caller. A task that names `reach.agents` has a name of at most 33 characters, since the actor of each of its runs carries the name and an agent tells the task by the text before the last `--`.

The caller needs no token of its own. It sends its request to `https://agents.tenir-door.svc/<team>/<agent>/<path>` with an `Authorization` header of any value, and the egress gateway puts a token for the calling run or session in its place. An agent that serves `per: session` also needs `Tenir-Session`; one that serves `per: tenant` takes no `Tenir-Session`, and the caller is its own tenant unless it sends `Tenir-Tenant` and the agent lists it in `serve.tenantsFrom`.

A caller that the agent does not list reads `403`, in the session driver's words, which name it: `growth/caller is not among the callers of notes`. A caller that is dropped keeps the rule and reads that `403` from the next placement of the agent on. A trial run of a task does not call the agents it names; only its runs after it is placed do. [The reference for `reach.agents`](../reference/record.md#workloadreach) has the rest.

A model of the platform is called the same way, by `reach.models` and at [an address of its own](../reference/packs.md#calls-from-a-task-or-an-agent).

## 6. What a caller reads

| When | Status | What the caller reads |
| --- | --- | --- |
| The agent answers | the agent's own | The agent's answer. After a restore, also `Tenir-Session-Restored`, below. |
| No token | `401` | The door's. |
| A caller the agent does not list | `403` | `pod:agent-callers/caller-b is not among the callers of notes` |
| A token that lives too long, or is bound to no pod | `403` | The rule, such as "mount a projected service account token for the door's audience in the calling pod, with the default life". |
| No `Tenir-Session` on an agent that serves per session | `400` | `notes serves one session for each caller and Tenir-Session: name the session` |
| `Tenir-Session` on an agent that serves per tenant, or the reverse | `400` | `notes serves per session and takes no Tenir-Tenant` |
| A name that is not 1 to 64 letters, digits, `.`, `_`, `-` | `400` | `"…" is not a name for a session or tenant: 1 to 64 letters, digits, '.', '_' or '-'` |
| The agent has `sessions.max` sessions | `429` | `notes has 3 sessions, which is as many as its settings allow` |
| The agent runs `atOnce` sessions and none can be suspended to make room | `503`, `Retry-After: 5` | `notes runs as many sessions as it may at once (2, its atOnce), and none of them can be suspended now to make room: try again later` |
| A session is resuming | `503` | Agent Substrate's router, with "still resuming". Retry. |
| The session driver has not read the agent's file yet | `503`, `Retry-After: 2` | `growth's session driver has not read this agent's file: try again later; the driver's log has the cause under the request id <id>` |
| The session driver did not answer the door | `503`, `Retry-After: 2`, `tenir-door-refusal: no-driver` | `this agent's session driver did not answer the door: try again later; this request's id is <id>` |
| The door has no route to the agent | `404` | `no such agent` |
| The team's calls fill the budget it has at the door | `503`, `Retry-After: 1`, `tenir-door-refusal: team-full` | `this team's agents hold as many requests as the door lets one team hold; try again later` |
| A session crashed and was never saved, or crashed again after three restores in ten minutes | `503`, no `Retry-After` | A sentence that tells the caller to end the session with `DELETE` on its `_tenir/session` path, and that the same name then opens a new, empty session |

A `503` with a `Retry-After` is a passing condition: wait that many seconds and send the request again. The sentences that name a request id are written in full: the driver's log holds the cause under the same id. After a restore, an answer carries `Tenir-Session-Restored: <time>`, an RFC 3339 time in UTC no later than the save the session went back to, until the session is saved again.

No cookie passes the door in either direction, and it drops any header a caller sends that begins with `ate-`, `x-envoy-` or `tenir-door-`.

## 7. How a session lives

The session driver, one for each team, times every session of the team's agents. The values below are the agent's file; a file that names none gets the default.

- **Idle.** A session with no request in flight for `serve.suspendAfter` (45 seconds for the sample, 10 minutes without it) is suspended. When the agent keeps files, the suspend waits until they are in storage. The next request resumes the session, and the files are there. Memory is not.
- **Saved.** A session that never goes idle is saved after `keep.saveEvery` (1 hour without it), at its first moment with no request in flight.
- **Room.** `allocation.atOnce` sessions run at once. A request for a session that is suspended, when that many run, suspends the quietest running session with no request in flight and takes its place. With none to suspend, the caller reads the `503` above.
- **Expiry.** A session that gets no request for `serve.sessions.expireAfter` (1 hour for the sample, 7 days without it) is deleted with its files. A caller that comes back with the same name gets a new, empty session. At most `serve.sessions.max` sessions exist, 100 without it, running or suspended.
- **End.** A caller ends its own session with `DELETE` on `/<team>/<agent>/_tenir/session` and the session's `Tenir-Session`. The answer is `204`. The same name then opens a new, empty session. A name with no session of the caller's reads `404`.

```bash
curl --cacert /run/door/ca.pem -X DELETE \
  -H "Authorization: Bearer $(cat /run/door/token)" \
  -H "Tenir-Session: s1" \
  https://agents.tenir-door.svc/growth/notes/_tenir/session
```

When a worker is going, its pod being deleted, the sessions on it are suspended at their first moment with no request in flight, at the latest 2 minutes after the worker began to go, and the next request resumes them on another worker with their kept files. A request still in flight at that moment is cut.

## 8. Change who calls it, what it reaches, and how many run

A change to a placed agent's `callers`, `resumeWithin`, `answerWithin`, `suspendAfter`, `sessions`, `keep.saveEvery`, its hosts, repositories and agents, or its `allocation.atOnce` is no new version. Edit `workloads/growth/notes/workload.yaml` in a pull request, as in [section 5 of your first workload](first-workload.md#5-a-new-version) for a task, and merge it once `tenir/verify` has passed. A change that asks more than the team has goes to ops too. Tenir then places the agent again, in a pull request of its own, and the change holds once the door serves the new placement and the team's session driver has read it: in the scenario, 65 seconds after the merge in the run its log shows, and the scenario judges within 120 seconds.

In the scenario, alice's change dropped `pod:agent-callers/caller-b` and listed `pod:agent-callers/stranger`. Then:

```text
call 12 (caller-b, dropped, calls): GET /growth/notes/notes from caller-b: 403 in 0.051 s
call 13 (stranger, listed now, calls): GET /growth/notes/notes from stranger: 200 in 0.169 s
call 14 (caller-a reads its notes after the change): GET /growth/notes/notes from caller-a: 200 in 0.144 s
```

A caller that is dropped keeps its sessions until they expire. Lowering `atOnce` below the number of sessions that run refuses every new session, with `503`, until their count falls below it; the status says so. A caller outside the charter's `callers` for the team is a `reach` change, and ops approve it.

### A new version of the agent

A change to a placed agent's `image`, its CPU or memory, its `serve.ready`, its `keep.files` or its `reach.model` is a **new version**: it changes the actor template that sessions are made from, and a session stays on the template it started on. Resizing inside the allocation is a new version too. A change of `serve.per` or `serve.tenantsFrom` is not one: every version of an agent shares them, and a change of either waits whole.

In the suite, `agent-version` shows this flow on a real Agent Substrate with two resizes, one of them marked `moveEveryone`. Each new version there is proven beside before its switch. A refusal, a failed proof and going back are shown by the keeper's own tests, not on a cluster.

This guide's main path also ran on a GKE cluster, on 2026-12-19, by the onboarding test with its agent part (`suite/onboard.sh --agent`), with a build of `main`, and again the same day with the release's candidate build, `tenir 0.9.0`, on a new cluster: from an empty cluster to an agent kept and called, with a new image placed beside the one that serves, proven by its scenarios and given to new sessions, a session suspended after its `suspendAfter` and resumed with its note, and a replaced worker under a session. [Agents on GKE](gke.md#agents-on-gke) has the details. These runs did not show a session resumed on another node, a store outside the cluster or over TLS, the 8-second promise under load or with a large image, callers outside the cluster, a second team's agent, or a new version going back, held, refused or failing its proof.

**What you do.** Build and push the new image, and edit `workloads/growth/notes/workload.yaml` in a pull request, as [a new version of a task](first-workload.md#5-a-new-version) does: name the new image by its digest, or change the limits. Merge it once `tenir/verify` has passed. Tenir drafts nothing for a file that is already complete. There is no `tenir` command for it. [Concepts](../concepts.md#a-new-version) says why Tenir works as it does here.

**What Tenir does, in order.** Each step that changes the record is a pull request of Tenir's own, and `tenir status growth/notes` says which step the agent is at.

1. **It places the new version beside the one that serves.** The pull request is titled `Place growth/notes's new version beside it on lab`, and is judged as a placement again of the charter's class for it. The agent's file then names both templates, and new sessions still get the version that serves. The status reads `it serves on its version <v>, and its new version <v'>, placed beside it, serves no caller yet`. The agent's file lists the team's trial account among its callers, which the session driver admits on the candidate route alone, so no caller reaches the new version.
2. **It tries the new version** through the door's candidate route, as it tried the agent before it first served: one Job as `tenir-trial`, at the version's accepted size, reading the ready path. It waits first until the door serves the file and the team's session driver has read it.
3. **It proves the new version,** when the trial passes and the agent has scenarios, while the version is still beside: one proof's Job, as for the version that serves, runs each scenario in fresh sessions of the new version through its candidate route. The status reads `it serves on its version <v>, and its new version <v'>, placed beside it, serves no caller yet: its trial passed, and its scenarios prove it before new sessions get it`, then what the proof says. Its verdict is written under the new version's own stem, never the one of the version that serves, in a pull request titled `growth/notes passes its scenarios on lab` (or `fails`) that Tenir merges alone. A resize, which keeps the image, is proven under its own verdict too. An agent with no scenario skips this step. If the agent's last scenario is taken away while a new version is beside, a proof that runs ends and the new version is given to new sessions once its trial passed, since nothing is left to prove it with and waiting for a scenario that may never come would leave it beside for good. A failed verdict leaves the new version beside, serving nobody, while the version that serves goes on serving every caller and keeps its own verdict: the status says `its trial passed, and new sessions do not get it`, with the first failure, Tenir says it once on your pull request, and proves the new version again by itself a day later, or at once when an accepted change is placed over it. A proof that decides nothing writes no verdict and runs again after its pause. A charter change between the proof and the switch that renders the version as another template means it is tried and proven again, and one that renders the version that serves as another template makes the agent unmet, with `it is proven again on its new template`, until that proof passes.
4. **It gives the new version to new sessions,** once main holds a verdict that keeps it, of its placement and of the template it would serve with, in a pull request titled `Give new sessions of growth/notes its new version <v'> on lab`, which Tenir merges alone. The gate checks that only the next version moved and that it is the accepted file. The version that served moves to the entry's `earlier` versions, and the agent's file keeps its template. From then on that verdict keeps the agent: no second proof runs because the version now serves.
5. **It drops the old version,** once Agent Substrate holds no actor on its template, of any state, in a pull request titled `Drop growth/notes's version <v> on lab` that it merges alone. The session driver then deletes the template. While sessions are still on an earlier version, the status says `it keeps its earlier versions for the sessions on them`, with how many sessions are on each. If Tenir cannot read the actors, it keeps every version, and the status says why.

A version is named `v` and eight hexadecimal characters of its image's digest. Where a live version already has that name, as when only a limit changed, Tenir adds six characters of the version's own fields.

**What the record holds.** The agent's entry under `agents` in `platform/<cluster>/platform.yaml` is the version that serves new sessions. Beside it, a new version is the entry's `next`, a whole entry of its own; after the switch, the version that served is in `earlier`, with its name and what reaches its template. This is an entry whose version that served first, `v4be1a3c5`, is earlier:

```yaml
agents:
- workload: growth/release-helper
  image: >-
    ghcr.io/acme/agents/release-helper@sha256:9f8e7d6c5b4a39281706f5e4d3c2b1a09f8e7d6c5b4a39281706f5e4d3c2b1a0
  serve:
    per: session
    ready: /healthz
    callers:
    - pod:helpdesk/web
    resumeWithin: 5s
    answerWithin: 2m
    suspendAfter: 10m
    sessions:
      max: 100
      expireAfter: 7d
  keep:
    files:
    - /data
    saveEvery: 1h
  reach:
    model: growth-openai
    hosts:
    - api.github.com
  allocation:
    cpu: 500m
    memory: 1Gi
    atOnce: 10
  placedAt: "2026-12-10T09:00:00Z"
  earlier:
  - name: v4be1a3c5
    image: >-
      ghcr.io/acme/agents/release-helper@sha256:4be1a3c5d7e9f0b2c4d6e8f1a3b5c7d9e0f2a4b6c8d0e1f3a5b7c9d1e3f5a7b9
    ready: /healthz
    cpu: 500m
    memory: 1Gi
    files:
    - /data
    model: growth-openai
```

[The record reference](../reference/record.md#placedagent) has every field, `next`, `earlier`, `version`, `trial` and `trying` among them. It is an entry from the gate's test fixtures, whose image names and callers are not yours.

**What happens to open sessions.** They stay on the version they started on, with their kept files, until they end or expire. With `serve.moveEveryone: true` on the new version, and the same `keep.files` as the version it replaces, the session driver moves each session to it at its next suspend, once it serves new sessions, instead of leaving it where it started, and the files go with it. The mark holds for the version it came with and for no later one.

**When the mark is held.** The agent's file holds a version marked `moveEveryone` only beside versions that keep the same directories. So when the version that serves is marked, a new version that keeps other directories is not placed beside it. A new version that is marked and keeps other directories than a live version is placed beside and tried, and given to new sessions only once no live version keeps other directories. Either way the status reads `its change is held back`, with which versions keep what and the ways on: accept the change without `moveEveryone`, or wait until the last session of the other version ends. It says the same once on the pull request that brought the change.

**A refused version.** When the trial refuses the new version, it stays beside, serving nobody, and the version that serves goes on serving every caller. The status says the trial's reason, and Tenir says it once on your pull request. It tries the new version again by itself once a day, and at once when an accepted change of the agent is placed over it. No decision is opened: no answer of ops' mends an image. To mend it, change the image, as for a first refusal.

**Going back.** Accept the earlier form of the agent again, in a pull request that restores that file. While sessions are still on that version and its form still renders the template it served with, Tenir gives it to new sessions again, in a pull request titled `Give new sessions of growth/notes its version <v> again on lab`, with no new trial, and no new proof while its verdict stands; one that has none is proven once it serves. Once it was dropped, or once a charter change renders its form as another template, it is a new version like any other, tried and proven before it serves. Where a refused new version is beside, accepting the form of the version that serves takes it off.

**Credentials.** While a new version is beside, and for as long as a refused one stays there, the agent's egress holds the credential of every live version's model, so sessions of the version that serves can reach the new version's model host. The charter already approved that model for this agent.

## 9. When a session crashes

A session whose sandbox or worker is gone without warning is read crashed by Agent Substrate. Tenir **reverts** it to its last durable save: the first request after the crash reads Agent Substrate's own `503`, the session driver reads the session and restores it, and the next request gets it as of its last save, with `Tenir-Session-Restored`. What the session wrote after that save is gone. With no request, the driver finds the crash within half a minute. A session whose process exits while its sandbox runs is reverted too, once two requests in a row get the router's own `503` with its words `upstream connect error or disconnect/reset before headers. reset reason: connection termination`.

A session that crashed before its first save, and one that crashed again after three restores in ten minutes, is not restored: it reads the `503` in the table above until its caller ends it. No scenario of the suite judges those two refusals. The notes sample's scenario `agent-fault-worker` shows the crash that is restored, and the dead process that is put back to its last save.

## 10. When something is wrong

| Where | What it shows |
| --- | --- |
| `tenir status growth/notes` | The agent's state and why: waiting to be placed, placed, whether the door was seen to serve it, and what it waits for. |
| `tenir status` | The platform: its components and their checks, including `door` and `agent-substrate`. |
| The pull requests of `tenir/…` branches on the record | What Tenir changed, and why it waits. |
| `kubectl -n tenir-runs-growth get events` | The session driver's Events, on the agent's ConfigMap `notes`: `Saved`, `Crashed`, `Reverted`, `SessionRefused` (the agent is at `sessions.max`), `SessionRemoved`, `VersionUnusable`, `FileNotTaken` and others. |
| `kubectl -n tenir-runs-growth logs <pod>` | The cause behind a fixed sentence, under the request id the caller read, in the log of the driver's leader. The Deployment `session-driver` has two pods and one leads: read the Lease's holder, `kubectl -n tenir-runs-growth get lease tenir-session-driver -o jsonpath='{.spec.holderIdentity}'`, and read that pod's log. |
| The Lease `tenir-session-driver` in `tenir-runs-growth` | Which replica of the driver leads. |

A caller's `tenir-door-refusal` header says which refusals the door made itself, `no-driver` and `team-full`, apart from the driver's, the router's and the agent's.

## What is not built

- **`tenir call`.** A caller sends the request itself.
- **Retiring an agent.** `tenir retire` opens the pull request that deletes the agent's files, and the placed agent stays: the keeper's status says "its removal waits for retiring to be built, so the agent stays placed as it was accepted".
- **A canary agent.**
- **Checks from live traffic**, such as slow answers or refused sessions, that would turn a kept agent unmet.
- **A proof on an owner's cadence.** A proof runs when a placement changes, or when a placed agent that has none gets its first scenario, and editing a scenario of one that has been proven starts none.
- **Callers outside the cluster.**
- **Ports other than 80**, and WebSockets and other long-lived connections.
- **Memory that survives a suspend.** Only the kept directories do.
- **Backups of kept files.** A save is a suspend into Agent Substrate's snapshot storage, and nothing copies it elsewhere.

## Next

- [Concepts](../concepts.md#agents): an agent, a session, the door and the session driver in plain words.
- [The record repository](../reference/record.md#serve): every field of an agent's file.
- [Architecture](../architecture/06-runtime-view.md): the order from a declaration to a served agent.
- [Security model](../security-model.md): who may do what, and what Tenir does not protect against.
- [Uninstalling](uninstalling.md): what happens to agents that serve when Tenir is removed.
