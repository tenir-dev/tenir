# Your first workload

This guide takes a team from the sample task to a workload of its own: an image of its agent, declared, accepted and kept by Tenir. Then it adds a workload that calls a model, and ships a new version of one. It is for a member of a team, on a record that the [quickstart](../quickstart.md) or [onboarding by hand](onboarding-by-hand.md) set up. The [concepts](../concepts.md) page has the words in one place. A workload that serves requests, an agent, has its own guide: [your first agent](first-agent.md).

## What you need

| What | Why |
| --- | --- |
| A record where `tenir status growth/echo` says kept | The quickstart ends there. Tenir has built the platform, and team `growth` has its runs namespace, `tenir-runs-growth`. |
| Your GitHub login in the charter's `people.teams.growth` | Only a member of a team declares, accepts and changes its workloads. The quickstart puts you there. |
| `tenir`, signed in | `tenir onboard` signed you in, and keeps the record's name beside the sign-in. |
| A tool that builds a Dockerfile, such as Podman, Buildah or Docker | Builds the image. |
| A registry that Tenir's Secrets can read | The one you gave onboarding. Tenir's wrap Jobs pull your image with the registry's push Secret, and the keeper reads it with the read Secret, or with the push Secret when there is no read Secret. |
| For section 4: someone in ops, and an API key for a model | Ops give the team the key; the record never holds it. |

The examples use team `growth`, the cluster `tenir`, the record `acme/tenir-record` and the registry `registry.example.com/acme`; replace them with yours.

## 1. Build an image

Tenir runs a **task**: a container that starts, works toward a goal, and exits. The image needs no SDK of Tenir's and no server. Tenir's sample agent, [`fixtures/agents/echo`](../../fixtures/agents/echo/), is the smallest one:

```dockerfile
FROM alpine:3.22@sha256:49340b346798875b5592e5d420241f2f9cfba5f47e62ebb1446a1b34734e898f

COPY agent /usr/local/bin/agent

LABEL dev.tenir.scenario.says-its-goal='{ goal: "Write the release notes", check: { output: "^The goal was: Write the release notes$" } }'
LABEL dev.tenir.pass="2 of 2"

ENTRYPOINT ["/usr/local/bin/agent"]
```

Its [`agent`](../../fixtures/agents/echo/agent) is a shell script: it reads its goal, prints a result and exits with 0. Yours runs your agent instead, and keeps the same shape.

### What Tenir reads from the image

| What | What Tenir does with it |
| --- | --- |
| Its `ENTRYPOINT` and `CMD` | Every run runs the image's own command. Tenir reads it when it wraps the image, and the keeper checks that the placed workload runs it before Argo CD applies it. |
| Its architecture | Tenir reads the image for the architecture of the cluster's nodes. Build it for theirs, `linux/amd64` or `linux/arm64`, or as an index that holds both. |
| Its exit code | The keeper checks every run's exit code. A run that does not exit with 0 breaks the workload's promise, and `tenir status` says so. |
| What it prints | A scenario's `output` check matches it. Its last lines, with AX's runner's line that the command ended, go into each run's result, at most 20 lines and 4 KiB, through the secret filter. |
| Its labels | The draft, below. |

A run of a scenario gets the scenario's goal in the environment variable `TENIR_GOAL`, and the scenario's `settings` as environment variables of their own. A run on the workload's schedule, or one that `tenir run` starts, gets no goal: the agent does its work without one, as `echo` does with "nothing in particular".

### The labels

The labels propose what the image's author knows: what to test, how many runs must pass, and what the agent calls. Tenir reads them to draft the workload's file, and takes from them only what the declaration left out.

| Label | What the draft takes from it |
| --- | --- |
| `dev.tenir.scenario.<name>` | A scenario named `<name>`, in lowercase letters, digits and inner hyphens. The value holds its fields in YAML's flow style: a `goal`, exactly one `check`, and optionally `settings` and `runs`. The check is `exitCode`, `output` (a regular expression the output must match) or `command` (a command that runs in the sandbox after the agent and must exit with 0). The draft writes it to `scenarios/<name>/scenario.yaml`. Repeat the label for each scenario. |
| `dev.tenir.pass` | How many runs of each scenario must pass, out of how many, such as `4 of 5`. Without it, each scenario runs once and must pass. |
| `dev.tenir.reach.hosts` | The hosts the agent calls, separated by commas. The first host that one of the team's credentials names becomes the workload's model; a host that no credential names becomes one of its hosts. When the declaration names a reach of its own, the draft leaves this label out. [Section 4](#4-a-workload-that-calls-a-model) says more. |

A label that does not read drafts nothing, and the card says why. A workload with no scenario can still be accepted, but it runs as a **draft**: on best effort, until the charter's draft period ends. [Scenarios](../concepts.md#scenarios) has their fields.

### Build and push it

Build it for your nodes' architecture, `linux/amd64` here, and push it to your registry:

```bash
podman build --platform linux/amd64 -t registry.example.com/acme/release-notes:1.0 .
podman push registry.example.com/acme/release-notes:1.0
```

## 2. Declare it, and read the card

```bash
tenir declare registry.example.com/acme/release-notes:1.0 --team growth
```

It opens a pull request in your name, from the branch `declare/growth/release-notes`, that adds `workloads/growth/release-notes/workload.yaml` with the image and the team alone. The workload is named after the image's last name; `--name` gives it another. `--dry-run` prints the file and opens nothing.

On its next tick the keeper comments on the pull request that it is drafting. It wraps the image with AX's runner, runs it once in a sandbox as a **trial**, under the charter's `draft` allocation and with no credential, and posts its **card** on the pull request. Tenir pushes nothing onto your pull request.

The card is the workload as Tenir would run it, and what the gate would ask of it. [Draft and card](../concepts.md#draft-and-card) shows one whole.

| Line | What it says |
| --- | --- |
| `Runs` | The image, pinned by digest, and when it runs: on its schedule, or on demand only. |
| `Keeps true` | The finish time of a run, and the scenarios with the pass rule. Without scenarios, that it runs as a draft, and for how long. |
| `May reach` | Its model's credential, its hosts and its repositories, then "nothing else". |
| `May use` | CPU and memory per run, how many runs at once, and from which allocation. |
| `Asks you first` | What Tenir asks the team before it changes it. |
| `While a decision is open` | What runs while a question about the workload waits for an answer. |
| `Not covered` | What no check covers, such as token spend. |
| `Still to prove` | What the trial has not shown yet. Placing the workload proves its scenarios. |
| `Needs ops` | What the gate will send to ops, with the charter's rule, or "nothing". |
| `Runs on` | The platform under it. |
| `Measured` | What the trial measured: the start time, the run time, CPU time, peak memory and the exit code. |
| `Refused hosts` | The hosts the egress gateway refused during the trial. |

Below the card come its notes, such as a label that did not read, the end of the trial's log, and, folded away, the drafted files. The draft pins the image by the digest the trial read. It gives each run half again the CPU and memory the trial used, at least 250m and 256Mi, and a finish time of twice the trial's run, at least five minutes.

### Change the draft

The draft adds no schedule: without one, the workload runs only when someone asks, with `tenir run`. To add one, or to change anything else, copy the drafted `workload.yaml` from the card onto the pull request's branch, change it there, and push. A schedule is cron, in UTC:

```yaml
run:
  schedule: "0 7 * * 1-5"
  finishWithin: 10m
```

`tenir accept` commits each drafted file that you have not changed since the card. A file you changed after the card stays as you wrote it.

## 3. Accept it, and wait until it is kept

```bash
tenir accept growth/release-notes
```

It commits the card's drafted files to the pull request in your name, except those you changed after the card, approves the pull request unless you opened it, waits up to 20 minutes for the gate's check `tenir/verify`, and merges once it has passed. It exits with 0 when the pull request is merged, with 1 when the gate failed it, and with 2 when it cannot be accepted or the gate gave no verdict in time. When it fails, it prints the gate's report, and the pull request stays open.

Then Tenir places the workload: it wraps the image again, and opens a pull request of its own that adds the workload to the platform as it was accepted. With the charter that `tenir init` writes, Tenir merges that pull request alone, since the team already has its namespace. Then it runs each scenario as many times as the pass rule says, each time in a fresh sandbox. When enough runs pass, the workload is **kept**.

```bash
tenir status growth/release-notes
tenir runs growth/release-notes
```

`tenir status` shows the card, the [state](../concepts.md#workload-states) and why. It reads `unmet` while Tenir places the workload and runs its scenarios, then `kept`, or `draft` for a workload with no scenario. `tenir runs` lists the runs of its proof, each with its scenario and whether it passed, and its own runs once it has some.

### When the gate waits for ops

Ops must also approve when the workload asks more than the team has: a host or credential beyond the team's `reach`, or more than its allocation. The card's `Needs ops` line names the rule, and the gate's report names ops. An approval starts no run of the gate, so once someone in ops has approved the pull request on GitHub, ask the gate to judge it again:

```bash
gh workflow run tenir-verify.yml --repo acme/tenir-record -f pr=<number>
```

Once `tenir/verify` has passed on the pull request, run `tenir accept growth/release-notes` again. Without that request, the gate judges open pull requests again every six hours. [Running the gate again](gate-setup.md#running-the-gate-again-after-an-approval) says more.

### When it is not kept

`tenir status growth/release-notes` says why: a scenario failed, a run broke a promise, or a decision is open. `tenir runs` shows each run's exit code, and `tenir runs growth/release-notes --log <run>` prints the end of its log. When Tenir needs the team to choose, it opens a decision, and `tenir status` lists it with its options. Answer it with `tenir decide <id> <option>`.

## 4. A workload that calls a model

The agent never holds the model's key. Ops put the key in a Secret on the cluster. The workload's egress gateway lets the agent reach the model's host, and puts the key into the header of each request to it.

Tenir's repository holds a sample agent that calls a model: [`fixtures/agents/chat`](../../fixtures/agents/chat/). It asks an OpenAI-compatible endpoint, `https://api.openai.com/v1`, for a chat completion; the build arguments `MODEL_URL`, `MODEL_HOST` and `MODEL` name another endpoint, its host and its model. Its labels name the host it calls and one scenario:

```dockerfile
LABEL dev.tenir.reach.hosts="${MODEL_HOST}"
LABEL dev.tenir.scenario.answers='{ goal: "Summarise the changes in one sentence", check: { exitCode: 0 } }'
```

### Ops: give the team the credential

The charter names each credential, and which team may use it. Ops add both, in a pull request to `charter/tenir.yaml` that the gate judges like any change to the charter:

```yaml
reach:
  growth:
    credentials: [growth-openai]
credentials:
  growth-openai: { host: api.openai.com, env: OPENAI_API_KEY }
```

| Field | What it says |
| --- | --- |
| `host` | The host whose requests get the key, named without a wildcard. |
| `env` | The variable the agent reads its key from. The agent gets it with the value `placeholder`, so that its client sends the header at all. |
| `header`, `prefix` | The header the key goes in, and what comes before it. Without them, `Authorization` and `Bearer`. |
| `key` | The Secret's key that holds the value. Without it, `token`. |

Then ops put the key in a Secret of the credential's name, in the team's runs namespace, labelled for AX:

```bash
read -rs KEY
kubectl --context <your-context> -n tenir-runs-growth create secret generic growth-openai --from-literal=token="$KEY"
kubectl --context <your-context> -n tenir-runs-growth label secret growth-openai ax.io/credential=true
```

The runs namespace exists once the team's first workload is placed, as `echo` is. Tenir and the record never hold the key: [the record reference](../reference/record.md#credential) has every field.

### The team: declare it

From a clone of Tenir's repository, build the sample, push it, and declare it as in sections 1 to 3:

```bash
podman build --platform linux/amd64 -t registry.example.com/acme/chat:1.0 fixtures/agents/chat
podman push registry.example.com/acme/chat:1.0
tenir declare registry.example.com/acme/chat:1.0 --team growth
```

The image's label names `api.openai.com`, and the team's credential `growth-openai` names that host, so the draft makes it the workload's model. The card's `May reach` line reads "its model through growth-openai".

The trial runs with no credential, and reaches only the hosts the declaration names. So it measures an agent that could not reach its model, and the card's `Measured` line shows that run, often a short one that failed. Check the drafted finish time and allocation against what a real run takes, and [change the draft](#change-the-draft) where they are short. The proof, once the workload is placed, runs with the key.

### Who approves what

| Change | Who approves |
| --- | --- |
| The credential and the team's reach, in the charter | Ops, in their pull request to the charter |
| The workload, when it names only what the charter gives the team | The team, with `tenir accept` |
| A host or credential the charter does not give the team | Ops as well: it is a `reach` change, which the charter that `tenir init` writes sends to ops |

The draft makes a host the workload's model only through a credential of the team's, so give the team its credential before you declare. A workload may reach every path and API on a host its reach names, and every request it sends to its credential's host carries the key: give the key only the rights the agent needs. [The security model](../security-model.md#reach) says what reach holds and what it does not.

## 5. A new version

A new version is a change to the workload's file in a pull request. No `tenir` command opens it yet.

Build and push the new image, and keep its digest. `podman push --digestfile` writes it to a file:

```bash
podman build --platform linux/amd64 -t registry.example.com/acme/release-notes:1.1 .
podman push --digestfile release-notes.digest registry.example.com/acme/release-notes:1.1
cat release-notes.digest
```

Clone the record, on a branch of its own:

```bash
gh repo clone acme/tenir-record && cd tenir-record
git switch -c release-notes-1.1
```

In `workloads/growth/release-notes/workload.yaml`, name the new image by its digest:

```yaml
image: registry.example.com/acme/release-notes@sha256:<the new digest>
```

Then commit, push and open the pull request:

```bash
git commit -am "growth/release-notes: version 1.1"
git push -u origin release-notes-1.1
gh pr create --fill
```

A new version is always its team's to accept, whatever the charter says, and your being on the team meets that need. Merge the pull request on GitHub once `tenir/verify` has passed. If the new version asks more than the team has, ops approve it too, as in [section 3](#when-the-gate-waits-for-ops).

Tenir drafts nothing for a file that is already complete, so it does not read the new image's labels. Add or change scenarios as files in the same pull request, under `workloads/growth/release-notes/scenarios/<name>/scenario.yaml`. The same kind of pull request changes the schedule, the finish time, the allocation or the reach.

Once it merges, Tenir places the new version beside the proven one that runs, proves it there, and switches to it when its scenarios pass. Meanwhile the running version goes on, and `tenir status` shows the workload as `unmet`. If the new version's scenarios fail, the running version stays, and the team gets one decision: keep the last version, or use the new one anyway. A draft has no scenarios, so its new version replaces it at once.

An agent's new version goes through the same kind of pull request, and then a flow of its own, since its sessions run on the version they started on: Tenir places the new version beside the one that serves, tries it before it serves anyone, proves it with the agent's scenarios, when it has any, in fresh sessions of the new version, and only then gives it to new sessions, each in a change of its own; `tenir status` says which step it is at. Sessions already open stay on their version with their kept files, unless the new version sets `serve.moveEveryone: true` and keeps the same `keep.files`, and Tenir drops the old version once no session is on it. To go back, accept the previous form again in a pull request: while sessions are still on that version, Tenir places it again as the version new sessions get, without a new trial and without a new proof while its verdict stands, under the charter's class for a placement again. A new version whose scenarios fail stays beside, serving nobody, while the version that serves goes on serving with its own verdict. [Concepts](../concepts.md#a-new-version) has the whole of it.

To take a task off the cluster, `tenir retire growth/release-notes` opens the pull request that deletes its files, and you merge it: until then the task stays as it is. For an agent it does the same, and the placed agent stays: Tenir has no way yet to take one off.

## Next

- [Concepts](../concepts.md#from-an-image-to-a-kept-workload): what happens from an image to a kept workload, step by step.
- [The record repository](../reference/record.md): every field of the workload's, the scenario's and the charter's files.
- [The `tenir` command line](../reference/cli.md#tenir-declare): `declare`, `accept`, `status`, `runs`, `decide` and `retire`.
- [Your first agent](first-agent.md): a workload that serves requests, from an image to its callers.
- [Security model](../security-model.md): who may do what, and what Tenir does not protect against.
