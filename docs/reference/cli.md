# The `tenir` command line

This page lists every `tenir` command, with its purpose, its usage line, its flags and one example. The overview groups them under the same headings as `tenir --help`, in the order you meet them. It is for anyone who runs Tenir by hand: ops setting up a cluster, a team declaring a workload, or someone reading what the gate runs.

The text here follows `tenir <command> --help` for Tenir 0.9.0. When the two differ, `--help` is right for the binary you have.

## Overview

### Start here

| Command | What it does | Who may use it | Where it acts |
| --- | --- | --- | --- |
| [`onboard`](#tenir-onboard) | Reads what GitHub, the cluster and the registry offer, and takes them to a task Tenir keeps | Whoever sets Tenir up on their own cluster | Reads only, for `discover`; the cluster, through your context |
| [`preflight`](#tenir-preflight) | Judges what a cluster offers against what the platform needs | Ops | Reads the cluster |
| [`login`](#tenir-login) | Signs you in through the `tenir` GitHub App | Anyone | GitHub |
| [`logout`](#tenir-logout) | Removes the sign-ins this machine keeps | Anyone | This machine |
| [`whoami`](#tenir-whoami) | Says who you are signed in as, which clusters this machine knows, and where a command goes that names none | Anyone | This machine |
| [`use`](#tenir-use) | Chooses the cluster that a command goes to when it names none | Anyone | This machine |

### Every day

| Command | What it does | Who may use it | Where it acts |
| --- | --- | --- | --- |
| [`declare`](#tenir-declare) | Declares an image as a team's workload | The team | GitHub, in your name |
| [`accept`](#tenir-accept) | Commits Tenir's draft to a declaration's pull request, then approves and merges it | The workload's team | GitHub, in your name |
| [`status`](#tenir-status) | Shows the platform, or one workload | Whoever can port-forward to the keeper | Through the keeper |
| [`run`](#tenir-run) | Starts a run of a workload | Whoever can port-forward to the keeper | Through the keeper |
| [`runs`](#tenir-runs) | Lists a workload's recent runs | Whoever can port-forward to the keeper | Through the keeper |
| [`decide`](#tenir-decide) | Answers a decision | The crew that owns the decision | GitHub, in your name |
| [`retire`](#tenir-retire) | Retires a workload | The workload's team | GitHub, in your name |

### Ops

| Command | What it does | Who may use it | Where it acts |
| --- | --- | --- | --- |
| [`hold`](#tenir-hold) | Stops every change Tenir makes to a cluster | Ops only | GitHub, in your name |
| [`release`](#tenir-release) | Lets Tenir change a held cluster again | Ops only | GitHub, in your name |
| [`pin`](#tenir-pin) | Keeps a component at a version | Ops only | GitHub, in your name |
| [`copy-images`](#tenir-copy-images) | Copies every image this release runs into the charter's registry, by digest | Ops | Registries, with the credentials of a Docker configuration file |

### The gate, and each step by hand

| Command | What it does | Who may use it | Where it acts |
| --- | --- | --- | --- |
| [`init`](#tenir-init) | Writes the starting files of a record repository | Ops | A local directory |
| [`install`](#tenir-install) | Prints the bootstrap manifests, or applies them, or prints how to remove Tenir | Ops | Prints only; with `--apply`, the cluster, with your kubeconfig's credentials |
| [`verify`](#tenir-verify) | Checks a change against the charter: the gate | Anyone; the gate's workflow runs it | A local clone of the record |
| [`render`](#tenir-render) | Renders a cluster's generated tree from a record | Anyone | A local clone of the record |
| [`follows`](#tenir-follows) | Prints the release the gate judges a change with | Anyone; the gate's workflow runs it | A local clone of the record |
| [`starts`](#tenir-starts) | Prints the commit each change under way began from | Anyone; the gate's workflow runs it | A local clone of the record |
| [`wrap`](#tenir-wrap) | Appends the runner layer to an image and pushes it | The keeper's wrap Job | A registry |
| [`check-wrap`](#tenir-check-wrap) | Checks a wrapped image against its original | Anyone | A registry |
| [`stage`](#tenir-stage) | Copies an agent's image into the charter's registry by its digest, as it is | The keeper's stage Job | Registries |

### Inside the cluster

| Command | What it does | Who may use it | Where it acts |
| --- | --- | --- | --- |
| [`keeper`](#tenir-keeper) | Runs the keeper | The keeper's Deployment | Inside the cluster |
| [`agent`](#tenir-agent) | Answers what people ask Tenir in Slack and in the console, with a model | The agent's Deployment | Inside the cluster |
| [`slack`](#tenir-slack) | Runs Tenir's Slack process, or prints the manifest of Tenir's Slack app | The Slack process's Deployment; ops, for the manifest | Inside the cluster; prints only, for the manifest |
| [`console`](#tenir-console) | Runs Tenir's console, the pages where people who can read the record sign in with GitHub | The console's Deployment | Inside the cluster |

### Help

| Command | What it does | Who may use it | Where it acts |
| --- | --- | --- | --- |
| [`help`](#tenir-help) | Prints help | Anyone | Prints only |

For the commands that act in your name, "Who may use it" is what the charter allows: the CLI asks the charter before it opens anything, and the gate checks the same rules again on the pull request, so a command run by someone the charter does not name is refused. For the others, the column says who they are for; the charter does not govern them.

`tenir` with no command prints the same help as `tenir --help`: the commands under these headings, then where to start. `tenir --version` prints the version:

```console
$ tenir --version
tenir 0.9.0
```

## Exit statuses

A status says the same on every command, so that a script can go by it:

| Status | What it says | What to do |
| --- | --- | --- |
| `0` | Done. For `declare`, `hold`, `pin` and `release`, that includes that what you ask for is so already. | Nothing. |
| `1` | It is not done, and it waits on nobody's word. The reason is on standard error, after `tenir:`. | Put it right, then run it again. When the reason is that Tenir or GitHub is not that far yet, only run it again a little later. |
| `2` | Nothing failed. It waits on a person, and the last lines say who does what. | Do what it says, such as merging the pull request. |
| `64` | The command line does not parse, such as an unknown flag or a missing argument. | See `tenir <command> --help`. |
| `66` | A command that judges could not read what it was to judge. Its `1` is a verdict, so this is no verdict. | Give it something it can read. |

For these commands, a status says more:

| Command | `1` also says | `2` says | `66` says |
| --- | --- | --- | --- |
| `accept` | The gate failed the pull request, or it cannot be accepted, such as before Tenir has posted its card. | It is not merged yet: the gate gave no verdict in time, or, with `--no-wait`, has given none so far. | |
| `decide`, `hold`, `pin`, `release`, `retire` | Another request of yours is in the way. For `decide` and `retire`, also: the decision is answered already, or the workload is gone already. | Your pull request is open, now or since you asked before, and nothing changes until a person merges it. | |
| `declare` | Another declaration waits under that name already, or one whose file could not be read. | | |
| `onboard` | A step failed. | A step waits on you. For `discover`, something missing is yours to fix; for `down`, your word. | |
| `preflight` | A requirement is not met. | | The cluster, the charter or the saved observations could not be read. |
| `verify` | A change is not allowed yet, or is refused. | | The revisions could not be read. |
| `check-wrap` | The image is not the original with the runner layer on top. | | An image could not be read. |

`declare` ends with `0` once its pull request is open, because Tenir has the next turn: it drafts the rest and posts its card. `hold`, `pin` and `release` end with `0` when `main` says already what you ask for, and open nothing.

`model-fetch`, `model-proof` and `service-proof`, which only Jobs of Tenir's run, have statuses of their own for those Jobs.

## Which cluster a command goes to

One machine can know several clusters. [`tenir onboard`](#tenir-onboard) adds one each time it sets one up, and [`tenir whoami`](#tenir-whoami) lists them. Each has its record, its keeper and its sign-in; two clusters whose records share Tenir's app share the sign-in too.

A command that names no cluster goes to the current one: the first that `tenir onboard` set up on this machine, until [`tenir use`](#tenir-use) names another. On a machine that onboarded several with 0.9.0 or earlier, it is the last of those. Setting up a second cluster does not move it. The end of that onboarding says so, with the line that moves it and the line that goes back. Taking Tenir off a cluster does not move it either: `tenir status` then says that Tenir was taken off, and names the clusters this machine also knows.

`--cluster <CLUSTER>` names another cluster for one command. For `status`, `run`, `runs`, `accept`, `decide`, `declare` and `retire` it is optional; `hold`, `pin` and `release` always need it. These come first to last:

1. The flags `--cluster`, `--record` and `--keeper`.
2. The variables `TENIR_RECORD_REPOSITORY`, for the record, and `TENIR_KEEPER`, for the keeper. With `--cluster`, the keeper is the one this machine knows for that cluster, and the variable counts only for a cluster it does not know. The record in the variable counts when it holds that cluster's charter; when it cannot be read, the command stops there.
3. What this machine knows of the current cluster.

`status`, `run`, `runs` and the commands that act in your name say which cluster they are on; with `--json`, only the platform's `status` does. A command that changes something says it on standard error before it acts, with the record and your login:

```text
On lab, in the record acme/record, as avery.
```

A command that means one cluster stops when the keeper that answers keeps another, or when the record has no charter for it, and nothing was asked or opened.

## One name for each kind of value

| What you give | Its name | Such as |
| --- | --- | --- |
| The record on GitHub | `--record <OWNER/NAME>` | `--record acme/record` |
| A folder that holds a record | `--dir <FOLDER>` | `--dir .` |
| A cluster, by its name in the record | `--cluster <CLUSTER>` | `--cluster lab` |
| A day, the last one that counts | `--until <DAY>` | `--until 2027-01-31` |
| A step of onboarding, the last to run | `--stop-after <STEP>` | `--stop-after record` |

Up to 0.9.0, some commands had other names for these. They still work, and say once, on standard error, what to type instead:

| Command | Up to 0.9.0 | Now |
| --- | --- | --- |
| `accept`, `decide`, `declare`, `hold`, `pin`, `release`, `retire` | `--repo <owner/name>` | `--record <OWNER/NAME>` |
| the same | `--local <DIR>` | `--dir <FOLDER>` |
| `init`, `render` | `--repo <folder>` | `--dir <FOLDER>` |
| `verify`, `starts`, `follows` | `--repo <folder>` | `--dir <FOLDER>` |
| `install` | `--repository <URL>` | `--record <OWNER/NAME>`, or the address |
| `slack`, `console`, which the cluster runs | `--repository <URL>` | `--record <URL>` |
| `onboard` | `--repository <name>` | `--record <OWNER/NAME>`, or the name alone |
| `onboard` | `--until <STEP>` | `--stop-after <STEP>` |

On `verify`, `starts` and `follows` the old name stays for good, and nothing is said of it: the gate's workflow in each record calls it, and no release changes that file.

## Acting in your name

`accept`, `decide`, `declare`, `hold`, `pin`, `release` and `retire` change the record. Each one opens a pull request in your name on the record repository, through GitHub's API, and the gate judges it like any other. Its commits, and the merge that `accept` makes, name you at your private GitHub address, `<id>+<login>@users.noreply.github.com`, rather than your own. Tenir merges only its own pull requests, so you merge yours once the gate has passed; `accept` is the one that merges for you.

They share these flags:

| Flag | Meaning |
| --- | --- |
| `--cluster <CLUSTER>` | The cluster, by its name in the record. `hold`, `pin` and `release` need it. For the others, see [Which cluster a command goes to](#which-cluster-a-command-goes-to). |
| `--record <OWNER/NAME>` | The record repository on GitHub. Env: `TENIR_RECORD_REPOSITORY`. Without either, the cluster's, as this machine knows it. |
| `--as <LOGIN>` | Who you are, on a record on this machine, or with a token set on purpose for automation. Otherwise, the person `tenir login` signed in. |
| `--token <TOKEN>` | A GitHub token set on purpose, for automation, with `--as`. Env: `TENIR_GITHUB_TOKEN`. |
| `--api <API>` | GitHub's API. Default: `https://api.github.com`. |
| `--dir <FOLDER>` | A folder that holds a record, as Tenir's local Git host keeps it for the test suite, instead of one on GitHub. It cannot be combined with `--record`. |

Without `--token`, these commands use the sign-in that [`tenir login`](#tenir-login) keeps. After [`tenir onboard`](#tenir-onboard), nothing needs to be set: it keeps each cluster's record beside the sign-in. Otherwise, set the repository once for a shell:

```bash
export TENIR_RECORD_REPOSITORY=acme/record
```

### A branch that is there already

Each of these commands names its branch after what you ask for, so asking a second time can meet the branch of the first. The command line, Slack, the console and `tenir onboard` go by one rule:

- **Its pull request is open:** nothing new is opened. You read that it waits already, with its link. When it asks for something else, such as a pin at another version, you read that too, and what to close first.
- **Its pull request merged or was closed, and the branch has not moved since:** the branch is deleted, and your request opens anew. The old pull request keeps its commits, and GitHub can restore the branch from it. What you closed stays closed for Tenir; asking again yourself is a new request.
- **It holds nothing that `main` lacks:** your request goes on from it.
- **It holds your own request, stopped before its pull request opened,** as when the network went away in between: the request is finished.
- **It holds any other commit that no pull request has:** the branch stays, and the command names it. Open a pull request from it, or rename or delete it, then ask again.

### What this machine keeps

Everything is in `~/.config/tenir`, or in `$TENIR_HOME` when it is set, readable by you alone:

| File | What it holds |
| --- | --- |
| `context.json` | The current cluster: its name, its record, the Client ID of Tenir's app and the path of the file with its client secret, the `tenir-verify` app's ID, and where its keeper answers. |
| `onboard/<cluster>.json` | A cluster that `tenir onboard` set up here, with the same facts and the steps done. |
| `clusters/<cluster>.json` | What another cluster had when `tenir use` moved on from it, where no onboarding on this machine holds it. |
| `login.json` | Your sign-in for the current cluster. |
| `sign-ins/<client id>.json` | Your sign-in through the app of another cluster, or of a record set up by hand. |

None of them but the sign-ins holds a secret: the client secret stays in its own file, and is read from there only to renew the sign-in that the install of Tenir's app made, which GitHub renews only with it.

Tenir 0.9.0 and earlier kept `context.json` and `login.json` alone, and the last cluster onboarded was the current one. It stays the current one, and the clusters onboarded before it are known by their own files. You do nothing for that. A sign-in for one of those is asked for once, with `tenir login --cluster <name>`, since each onboarding replaced the sign-in before it. An earlier release that you go back to reads the same `context.json` and `login.json`, and acts on the current cluster. To go on with another cluster there, such as one whose onboarding is half done, run `tenir use <name>` before you go back.

## Through the keeper

`run`, `runs` and `status` talk to the keeper's HTTP endpoints, and `retire` does for a model, to say who still calls it. The endpoints listen on port 8080 inside the cluster. After `tenir onboard`, each command opens its own port-forward to the keeper's Service on the cluster, through the kube context and the kubeconfig it was installed with, as `kubectl port-forward` does, for as long as it runs. Otherwise, reach them with a port-forward, and leave it running while you use the commands:

```bash
kubectl --context kind-lab -n tenir-system port-forward svc/tenir-keeper 8080:8080
```

They first ask the keeper which cluster it keeps, and stop when it is not the one you mean. They share two flags:

| Flag | Meaning |
| --- | --- |
| `--cluster <CLUSTER>` | The cluster, by its name in the record: one that `tenir whoami` lists. Without it, the current one. |
| `--keeper <URL>` | The keeper's address, through a port-forward of yours. Env: `TENIR_KEEPER`. Without either, the cluster's keeper, through a port-forward of the command's own, else `http://127.0.0.1:8080`. Until onboarding has installed Tenir on a cluster, it has no keeper, and the commands say so. |

The keeper does not sign people in yet. Whoever may port-forward to it may use these commands, so who may do that is decided by who may port-forward into `tenir-system`.

---

## `tenir accept`

Accept a drafted workload: commit Tenir's draft, approve and merge it, in your name.

```text
tenir accept [OPTIONS] <WORKLOAD>
```

It works on the declaration's own pull request: the open one from the branch `declare/<team>/<name>`, or the one `--pull` names. That pull request must have been opened by a member of the workload's team and must hold the workload's file.

First, when main has moved past the pull request, it brings main into the pull request's branch with a merge, in your name, as GitHub's "Update branch" does, so that the gate judges the declaration's own files over main as it is, and says so in its output and on the pull request. On GitHub, whether main moved is read from the comparison with the base. A merge that would conflict stops it, with nothing pushed and the checkout as it was: bring main in by hand, resolving the conflict, then accept again. A pull request from a fork that does not allow edits by maintainers is said as such. It stops too when main moved since Tenir's card in the charter, on which every line of the card rests: Tenir posts a new card on main as it is, and you accept that one. When main moved since the card in other workloads alone, of the team or of any other (an agent the declaration reaches must still list it among its callers), it says again over main as it is what the card says that rests on them: what needs ops, from the gate's dry run of the declaration with its draft over main, and, for an agent whose draft proposed its sessions at once, how many fit beside the team's other workloads. Where both say what the card says, it goes on, and says in one line that main moved in other workloads and that the card still holds; where one differs, it stops, says what the card says and what it would say now, and Tenir posts a new card. Where this `tenir` cannot read the record on main whole, a charter or workload file among them, it stops and says which file. Tenir's keeper makes a card again by the same test, and accepting from the console, from Slack or in `tenir onboard`'s sample says the card again the same way. The comparison is made by this `tenir` and by the keeper, each with its own packs: Tenir drafts nothing over a change of yours: if you changed the workload's files since the card, it posts the new card once each is again as the card drafted it or as it was when the card was made. Otherwise, if `tenir accept` stops and no new card comes, they read the card differently, and you update `tenir` to the keeper's version. And it stops when the workload file at the head names another image than the card drafted: what is accepted is what the card tried, and Tenir posts a new card for the image at the head. Then it commits Tenir's draft onto the pull request's branch, in your name. The draft is in Tenir's latest card on the pull request: the last comment with Tenir's mark that the charter's `bot` wrote. A comment anyone else wrote is ignored, and so is a card edited after Tenir posted it. When the only card there is of another workload, such as before the folder got another name, it stops, with nothing committed and nothing approved: wait for the card of this one, or give it a pull request of its own. A task that was an agent, or the other way round, gets no card any more once you completed its file yourself, and is accepted as it is: with scenarios, that takes a `pass` rule too. Only what the head lacks is committed, and only files under `workloads/<team>/<name>/`. A file you changed, added or deleted in the pull request after the card stays as you left it. [A model](#a-model) is different: once a file of it changed after the card, `tenir accept` refuses it until there is a card of the files as they are. The draft goes only onto the head that was read and checked: when somebody pushes in between, `tenir accept` stops, with nothing committed and nothing merged. The approval names that head too. On GitHub, it does not commit to a pull request from a fork.

Then it approves the pull request, reads the gate's check, `tenir/verify`, as the `tenir-verify` app posted it on the pull request's head, and merges only once it has passed. On GitHub, a commit of the draft starts a new run of the gate, so `tenir accept` waits for the gate's verdict on the head it leaves, for 20 minutes at most, reading the check every 5 seconds, and merges once the gate has passed. An approval starts no run of the gate: when GitHub took yours and the gate's verdict fails, that verdict may be from before your approval, so `tenir accept` asks the gate's workflow once to judge the pull request again and goes by its next verdict. If the gate fails the pull request, it prints the gate's report and the pull request stays open and approved. With `--no-wait` it does not wait: if the gate has not passed yet, the pull request stays approved and open, and you run `tenir accept` again once it has. Approving your own pull request is skipped, since GitHub does not allow it. Another pull request that touches the same file is left alone.

Everyone who pushed to the pull request is then of the workload's team, so the gate counts the declarer as its author. See [`tenir verify`](#tenir-verify).

| Argument or flag | Meaning |
| --- | --- |
| `<WORKLOAD>` | The workload, as `<team>/<name>`. |
| `--pull <NUMBER>` | The declaration's pull request, by its number. Without it, the open pull request from `declare/<team>/<name>`. |
| `--verify-app <ID>` | The ID of the `tenir-verify` app, whose check is the gate's. Without it, `TENIR_VERIFY_APP_ID` in the shell, else the one this machine knows for the cluster, else the record repository's variable of that name. With `--cluster`, the one this machine knows comes before the shell's. |
| `--no-wait` | Do not wait for the gate's verdict. |
| `--cluster`, `--as`, `--record`, `--api`, `--token`, `--dir` | See [Acting in your name](#acting-in-your-name). |

Who may use it: a member of the workload's team.

It exits with 0 when the pull request is merged, with 1 when the gate failed it or it cannot be accepted, and with 2 when it waits: the gate gave no verdict in time, or none yet with `--no-wait`.

```bash
tenir accept growth/notes-agent
```

## `tenir decide`

Answer a decision in your name, in a pull request of yours.

```text
tenir decide [OPTIONS] <ID> <OPTION>
```

A decision is a file under `decisions/` that Tenir opens when it needs a crew to choose, with its options and what happens until someone answers. Only the crew that owns the decision may answer it, once, and not after Tenir has withdrawn it.

| Argument or flag | Meaning |
| --- | --- |
| `<ID>` | The decision, as its file's name under `decisions/`, without `.yaml`. |
| `<OPTION>` | The option to take. |
| `--cluster`, `--as`, `--record`, `--api`, `--token`, `--dir` | See [Acting in your name](#acting-in-your-name). |

Who may use it: the crew that owns the decision, as its `owner` names it.

```console
$ tenir decide upgrade-ax-28c414720e32-prove-check retry
On lab, in the record acme/record, as avery.
upgrade-ax-28c414720e32-prove-check is not answered yet. To answer it with retry, merge #41: https://github.com/acme/record/pull/41
Until then Tenir does not act on it. Merge #41 yourself once the gate has passed.
```

`tenir status` prints this command for each option of an open decision, ready to paste.

Asked again while that pull request is open, it opens nothing. It says that your answer is waiting already, which one it is, and how to give another:

```console
$ tenir decide upgrade-ax-28c414720e32-prove-check undo
On lab, in the record acme/record, as avery.
tenir: your answer to upgrade-ax-28c414720e32-prove-check is already waiting in #41, and it is retry, not undo: https://github.com/acme/record/pull/41
To answer undo instead, close #41 and answer again.
```

## `tenir declare`

Declare an image as a team's workload, in a pull request in your name.

```text
tenir declare [OPTIONS] --team <TEAM> <IMAGE|--model <SOURCE>>
```

It opens a pull request from `declare/<team>/<name>` that adds a minimal `workloads/<team>/<name>/workload.yaml`. When that name was declared before, the branch may still be there: see [A branch that is there already](#a-branch-that-is-there-already). The keeper picks it up, drafts the rest of the file and posts it in its card on the pull request. For a task it wraps the image and runs it once. For an agent it copies the image into the charter's registry by its digest with [`tenir stage`](#tenir-stage), reads the ports it exposes, its volumes and its health check's path, and tries it once, as one session of a draft version that serves nobody, through the door's candidate route, where the trial needs nothing a person must approve: the platform for agents is built (Agent Substrate, the worker pool and the door, none waiting for a change), the team has an agent placed already, the charter lets Tenir place the draft version alone and has a `draft` allocation, the guard on the keeper's right to start the trial's Job is on the cluster, and the worker pool has room for the one session. Otherwise the card says the image was not tried, and which of these was missing. The trial runs at the charter's `draft` allocation, as the team's trial account, with no model credential and only the declared hosts the charter already lets the team reach. An image whose ready path does not answer 200 on port 80, or whose session never comes up within the wakeup probe's time, is not proposed, and the pull request says why. A start that comes to more than 8 seconds at the declared CPU is said on the card, with what to do, and proposed all the same: the trial's start may include the image's pull. The trial tells a session driver's refusal from an agent's own answer by the driver's words, since the driver puts no mark of its own on a refusal that reaches a caller: an agent whose own error answer holds those words gets a card that says its trial told nothing of the image, not a refusal. Tenir pushes nothing onto the pull request: [`tenir accept`](#tenir-accept) commits the draft in your name and accepts it.

| Argument or flag | Meaning |
| --- | --- |
| `<IMAGE>` | The image, such as `ghcr.io/acme/agent:1.4`. |
| `--model <SOURCE>` | Instead of an image: a model on Hugging Face, `hf://owner/model`, with `:revision` or without. [Not ready yet](#a-model). |
| `--team <TEAM>` | The team that owns the workload. |
| `--name <NAME>` | The workload's name. Without it, the image's last name: `notes-agent` for `ghcr.io/acme/notes-agent:1.0`. At most 42 characters, and at most 40 for an agent. For a model, the model's last name: at most 30 characters, starting with a letter. |
| `--agent` | The image serves HTTP on port 80 as an agent, rather than running as a task. |
| `--caller <CALLER>` | With `--agent` or `--model`: who may call it, `team/name` for a Tenir task or agent or `pod:namespace/account` for a pod's service account. Repeat it for each caller. Tenir does not guess callers: an agent or a model with none cannot be accepted. |
| `--traffic <FILE>` | With `--model`: a file with the classes of its calls and what each is promised, as the workload file has them under `traffic:`. |
| `--dry-run` | Print the file instead of opening the pull request. It needs no sign-in. |
| `--cluster`, `--as`, `--record`, `--api`, `--token`, `--dir` | See [Acting in your name](#acting-in-your-name). |

Who may use it: a member of the team.

```console
$ tenir declare ghcr.io/acme/notes-agent:1.0 --team growth --dry-run
Declare growth/notes-agent on a branch declare/growth/notes-agent
=== workloads/growth/notes-agent/workload.yaml
# Declared with tenir declare. Tenir drafts the rest of this file in its card on this pull request.
kind: Workload
version: v1alpha1
type: task
team: growth
image: ghcr.io/acme/notes-agent:1.0
```

With `--agent`, the file says `type: agent` and lists the callers:

```console
$ tenir declare ghcr.io/acme/notes-agent:1.0 --team growth --agent --caller pod:agent-callers/caller-a --dry-run
Declare growth/notes-agent on a branch declare/growth/notes-agent
=== workloads/growth/notes-agent/workload.yaml
# Declared with tenir declare. Tenir drafts the rest of this file in its card on this pull request.
kind: Workload
version: v1alpha1
type: agent
team: growth
image: ghcr.io/acme/notes-agent:1.0
serve:
  callers: ["pod:agent-callers/caller-a"]
```

[Your first agent](../guides/first-agent.md) goes on from there.

### A model

Models are not ready in this release: with `--model` the command says so and opens nothing. This is what it will do.

The pull request adds a file of `type: model` with the source, and with the callers and the classes when you give them. The keeper reads the model's files on Hugging Face, and no weights: it uses no GPU and starts nothing. Then the pull request gets one of three answers:

- **Its card.** It says who is served and how fast, on how many GPUs, what is still to prove, what ops approve, and what is not covered. It holds the workload file with the rest filled in: the commit that a branch or no revision stands for today, the name that callers send, and the GPUs. Tenir takes the type in the team's share that holds the model with the fewest GPUs, with room for one version to serve and one to be tried beside it, as far as the share goes. A type that surely holds it goes before one that may be too small. `tenir accept` commits the file in your name.
- **One question,** when the file does not say who calls the model, or what its calls look like and are promised. The comment has the lines to paste, with a blank for each number: Tenir fills in none of them, and names each one that is still blank once you have pasted them.
- **Why it cannot be served,** in one sentence with what to do, such as a model that no GPU of the charter holds. `tenir status` says it too.

A model has a pull request of its own. Where one changes other workloads too, Tenir answers for none of them but to say so, and `tenir accept` takes none of them: give each its own. A model that `main` has and the pull request turns into something else counts too, and a new name for an accepted model takes two pull requests: one that adds the new name, then one that takes the old one out. A file that Tenir cannot read, or that does not say its `type`, is named on the pull request and in `tenir status`, with the field or the line and what to correct.

When you change the file, Tenir answers again. When what stops the model is not in the file, such as a token that ops have to give, or Hugging Face that does not answer, Tenir looks again by itself. While Hugging Face does not answer, what Tenir said last stands, as long as the file and the charter still say what it was about. When somebody edits Tenir's newest answer, Tenir gives it again, three times at most until the pull request changes.

`tenir accept` takes a model only on a card that is Tenir's newest answer and that nobody edited, and only with the files that the card holds or was made from, the scenarios too. After any other change, wait for the next answer. It reads the newest answer and the head again right before the merge, so an answer that comes while the gate judges stops it.

The file stays yours. When nothing is missing, Tenir changes no line of it: only lines that end in CRLF, or a last line without an end, get the end that a card can carry, and the card says so. When something is, Tenir adds it beside your lines and keeps your comments. In the rare file that cannot take them, Tenir writes it anew, and the card says that your comments are gone.

A model that asks for a sign-in is read with the token in the Secret that the charter names as `checkpoints.readSecret`, under the key `HF_TOKEN`. A model in an object store or in a volume cannot be read yet.

## `tenir follows`

The release the gate judges a change with: the newest of the one given and those the record's platform files name at each revision.

```text
tenir follows [OPTIONS] --at-least <VERSION> <REVISIONS>...
```

It reads `release` from `platform/<cluster>/platform.yaml` at each revision and prints the newest of those and `--at-least`. The gate's workflow uses it to choose which Tenir image runs [`tenir verify`](#tenir-verify), so a pull request can move the gate to a newer release but never back to an older one.

| Argument or flag | Meaning |
| --- | --- |
| `<REVISIONS>...` | The revisions whose platform files count, such as the base and the head. |
| `--at-least <VERSION>` | The release the gate's workflow names. The answer is never older. |
| `--dir <FOLDER>` | The folder that holds the record. Default: `.`. |

```console
$ tenir follows --at-least 0.9.0 main HEAD
0.9.0
```

## `tenir starts`

The commit each change under way began from, at a revision.

```text
tenir starts [OPTIONS] <REVISION>
```

It prints one commit per line, read from the changes under way in the record's platform files. The gate judges a revert by comparing it with the commit its change began from, so the gate's workflow fetches these commits as well as the base and the head. It prints nothing when no change is under way.

| Argument or flag | Meaning |
| --- | --- |
| `<REVISION>` | The revision whose changes under way to read, such as the base. |
| `--dir <FOLDER>` | The folder that holds the record. Default: `.`. |

```bash
tenir starts main
```

## `tenir init`

Write the starting files of a record repository.

```text
tenir init [OPTIONS] --cluster <CLUSTER> --ops <LOGIN>
```

It writes four files: `charter/<cluster>.yaml`, the gate's workflow `.github/workflows/tenir-verify.yml`, `CODEOWNERS` and `README.md`. It never overwrites a file, so running it again changes nothing. With `--from-preflight`, the charter's `mustReuse` is filled in from what preflight found: the GitOps engine and the registry. With `--snapshot-setting`, the charter's `snapshotStorage` passes Agent Substrate's storage settings on, with its object-store plugin's environment from `--snapshot-plugin-env` and the Secret that `--snapshot-secret` names; the store's keys never go in the record. With `--image-credential-provider-config` and `--image-credential-provider-bin-dir`, the charter's `imageCredentialProvider` names how the nodes sign in to the registry. With `--database-volume-size` or `--database-storage-class`, the charter's `databaseVolume` names the volume of Agent Substrate's database.

| Flag | Meaning |
| --- | --- |
| `--cluster <CLUSTER>` | The cluster the charter is for. |
| `--for <WHAT>` | What the cluster is for: `tasks`, the default, or `models`, as [`tenir onboard`](#a-cluster-for-models) says. For models, with `--from-preflight`, the charter's `gpus` and `checkpoints` come from the nodes in the report; without it, they are examples to fill in. While this release serves no model, `models` writes nothing and says so. |
| `--gpu-nodes <KEY=VALUE>` | The label of the nodes with GPUs, such as `cloud.google.com/gke-accelerator=nvidia-l4`, where none is there yet. It goes with `--gpu-memory`, `--gpus-per-node`, `--cpu-per-gpu` and `--memory-per-gpu`, such as `23034Mi`, `1`, `6` and `19Gi` for one L4, and the five stand for what the nodes say. |
| `--gpu-memory <[TYPE=]SIZE>` | The memory of one GPU as `nvidia-smi --query-gpu=memory.total --format=csv` shows it on the node, not as the GPU is sold. Needed too where a node does not report it. Name each type where there are several, such as `nvidia-l4=23034Mi`. |
| `--ops <LOGIN>` | The login of someone in the ops crew. Repeat it for each. A bot cannot be ops. |
| `--bot <BOT>` | The login that Tenir's pull requests come from: the `tenir` GitHub App's bot. Default: `tenir[bot]`. |
| `--from-preflight <FILE>` | A report of `tenir preflight --json`, to fill in what the charter must reuse. |
| `--dir <FOLDER>` | The folder to write the record into. Default: `.`. |
| `--snapshot-setting <KEY=VALUE>` | One of Agent Substrate's storage settings, under the installer's own name, for the charter's `snapshotStorage.settings`: `storage.snapshotLocation`, which is needed, such as `s3://acme-snapshots/`, the other `storage.*` settings, and `gcp.projectID`. Repeat it for each. |
| `--snapshot-plugin-env <NAME=VALUE>` | One variable of the object-store plugin's environment, such as `ATE_STORAGE_BACKEND=s3`, for `snapshotStorage.plugin`. Repeat it for each. Needs `--snapshot-setting`. |
| `--snapshot-secret <NAME>` | A Secret you make in `ate-system`, whose keys become the plugin's environment too, for `snapshotStorage.secret`. Needs `--snapshot-setting`. |
| `--image-credential-provider-config <PATH>`, `--image-credential-provider-bin-dir <PATH>` | How the nodes sign in to your registry: the config file of their image credential provider, and the folder of its plugins, both as paths on the nodes. Needed when your registry asks the nodes to sign in. Give both or neither. On GKE, for example, they are `/etc/srv/kubernetes/cri_auth_config.yaml` and `/home/kubernetes/bin`. They go in the charter's `imageCredentialProvider`. |
| `--database-volume-size <SIZE>` | The size of Agent Substrate's database volume, such as `100Gi`, at least `1Gi`. A cloud's disk quota must allow it. Without it, `500Gi`. It goes in the charter's `databaseVolume`. |
| `--database-storage-class <CLASS>` | The StorageClass that Agent Substrate's database volume is made from. Without it, the cluster's default. It goes in the charter's `databaseVolume`. |

```console
$ tenir init --cluster lab --ops avery --from-preflight ../preflight.json
wrote   charter/lab.yaml
wrote   .github/workflows/tenir-verify.yml
wrote   CODEOWNERS
wrote   README.md
```

## `tenir install`

Print the bootstrap manifests that start Tenir on a cluster, or apply them.

```text
tenir install [OPTIONS] --cluster <CLUSTER>
```

It prints, and applies nothing unless `--apply` is given. The manifests are Tenir's namespace `tenir-system`, the keeper's accounts and roles, the keeper itself, and Argo CD's projects and applications for the record. On a cluster without a GitOps engine they also hold Argo CD. They end with placeholders for two Secrets: `tenir-github-app` in `tenir-system`, the keeper's GitHub credentials, and `tenir-record-repository` in `argocd`, Argo CD's read access to the record. Replace every `REPLACE-ME` value on the cluster, never in the record repository. These are the only objects a person applies by hand; afterwards the record holds the same objects, and Argo CD applies them.

With `--gitops none`, it also says on standard error that the manifests must be applied twice: the first pass creates Argo CD's resource definitions, which its projects and applications need.

With `--apply` and `--context`, it applies them itself instead of printing them, with the credentials of that context of your kubeconfig, as `kubectl apply --server-side --force-conflicts` does: server-side, as the field manager `tenir`. Namespaces and resource definitions go first; then, once every definition in the manifests is `Established`, the rest. It waits for the definitions up to two minutes. A Secret that is on the cluster already is left as it is, so the placeholders never replace a credential you have put there. An object that is as the manifests say is left unchanged, so running it again changes nothing. It ends with a count of what it applied, what it left unchanged and which Secrets it left as they were. The keeper gets no right from it: it is your apply, through your kubeconfig.

It writes no Secret for the snapshot store: you make the one the charter's `snapshotStorage` names, in `ate-system`, as [onboarding by hand](../guides/onboarding-by-hand.md#7-install-tenir-on-the-cluster) shows. It writes no registry Secret either: with `--charter`, the keeper reads the registry with the Secret the charter's `registry` names, and Tenir's service accounts name its pull secret, as the record renders them afterwards. You make each of them in `tenir-system`, with the rights you choose, before the keeper starts.

With `--uninstall`, it prints the commands that remove Tenir instead, in order, and what stays. With `--record` too, the command that deletes Argo CD's Secret for the record, `tenir-record-repository`, is ready to run: it deletes the Secret only when it is for that repository. See [Uninstalling](../guides/uninstalling.md).

| Flag | Meaning |
| --- | --- |
| `--cluster <CLUSTER>` | The cluster's name in the record. |
| `--record <OWNER/NAME>` | The record, which the GitOps engine clones from GitHub, or its whole address, such as `https://git.example.com/acme/record.git`. Needed unless `--uninstall` is given. |
| `--gitops <GITOPS>` | The GitOps engine already on the cluster: `argo-cd` when Argo CD is already there, `none` when there is none and the manifests should install Argo CD. Default: `none`. |
| `--image <IMAGE>` | The keeper's image. By default, this release's. The keeper's Jobs run the same image. |
| `--registry-endpoint <REGISTRY_ENDPOINT>` | Where the keeper and its Jobs reach a registry elsewhere than at its name, as `<registry>=http://<host>` or `<registry>=https://<host>`, such as `localhost:5001=http://kind-registry:5000`. Repeat for more. |
| `--registry-read` | The keeper reads the registry with the Secret `tenir-registry-read`, in its namespace, and never without it: it waits for the Secret, and asks the registry nothing as anyone. Make the Secret before the keeper. For a charter with the older `mustReuse.registry`. |
| `--charter <FILE>` | The record's charter, such as `charter/lab.yaml`. When it names its `registry`, the keeper reads with that registry's Secret and Tenir's service accounts name its pull secret, as the record renders them afterwards. Tenir writes none of them: make them before the keeper. When it allows models, `--gitops argo-cd` also prints the applications `tenir-serving` and `tenir-models` with their projects, which the cluster's own Argo CD needs to apply what models run on and the models themselves; this release serves no model yet. |
| `--uninstall` | Print what to delete, in order, to remove Tenir, and what stays. |
| `--apply` | Apply the manifests to the cluster instead of printing them, with your own kubeconfig's credentials. Needs `--context`. |
| `--context <CONTEXT>` | The kubeconfig context of the cluster to apply to, such as `kind-lab`. With `--apply` only. |
| `--kubeconfig <FILE>` | The kubeconfig file. Without it, `$KUBECONFIG` or `~/.kube/config`, as kubectl reads them. With `--apply` only. |

```bash
tenir install --cluster lab --record acme/record > install.yaml
tenir install --cluster lab --record acme/record --apply --context kind-lab
tenir install --cluster lab --record acme/record --charter charter/lab.yaml > install.yaml
```

## `tenir hold`

Stop every change Tenir makes to a cluster, in your name; ops only.

```text
tenir hold [OPTIONS] --cluster <CLUSTER>
```

It opens a pull request that sets the charter's `state` to `held`. Until you merge it, Tenir is not held and can still change the cluster. Once it has merged, the gate fails every pull request from Tenir, and from its next pass on the keeper opens and merges nothing. Scheduled runs go on; a run that someone asks for does not start. [`tenir release`](#tenir-release) undoes it.

| Flag | Meaning |
| --- | --- |
| `--cluster <CLUSTER>` | The cluster whose charter changes. Its charter must be in the record. |
| `--as`, `--record`, `--api`, `--token`, `--dir` | See [Acting in your name](#acting-in-your-name). |

Who may use it: ops only.

```console
$ tenir hold --cluster lab
On lab, in the record acme/record, as avery.
Tenir is not held on lab yet. To hold it, merge #42: https://github.com/acme/record/pull/42
Until then Tenir can still change lab. Merge #42 yourself once the gate has passed.
```

Asked again while that pull request is open, it opens nothing, says that it waits already, and that Tenir is not held until it is merged. Once it has merged, it opens nothing either:

```console
$ tenir hold --cluster lab
On lab, in the record acme/record, as avery.
Tenir is held on lab already.
```

`tenir status` says `held by ops` once the keeper has read it. On a cluster that is held already, the command says so and opens nothing.

## `tenir keeper`

Run the keeper, inside the cluster.

```text
tenir keeper [OPTIONS]
```

This is the mode the keeper's Deployment runs (`args: [keeper]`); people do not run it by hand. Each tick is one look at the record and the cluster, and at most one step, such as opening or merging one of Tenir's own pull requests. It holds the lease `tenir-keeper` in its namespace, so only one keeper acts at a time. It serves `/healthz`, `/metrics` and `/status` on `--listen`, the runs endpoints that [`tenir run`](#tenir-run) and [`tenir runs`](#tenir-runs) use, and, where the charter names a Slack channel, those of [Tenir's Slack process and its agent](../guides/slack.md).

Besides its flags, it reads these from its environment, which the manifests of `tenir install` and the record set:

| Variable | Meaning |
| --- | --- |
| `TENIR_CLUSTER` | The cluster's name in the record. |
| `TENIR_REPOSITORY` | The record repository's URL on GitHub. |
| `TENIR_GIT_HOST` | The Git host. This release works with `github` only. |
| `TENIR_GITHUB_APP_DIR` | A directory with the files `app-id`, `installation-id`, `private-key.pem` and `verify-app-id`, mounted from the Secret `tenir-github-app`. |
| `TENIR_KEEPER_IMAGE` | The keeper's own image, which its Jobs also run. `tenir install` and the record always set it. |
| `POD_NAME`, `POD_NAMESPACE` | The lease's holder and namespace. |

| Flag | Meaning |
| --- | --- |
| `--tick <TICK>` | How often the keeper looks at the record, in seconds. Env: `TENIR_TICK_SECONDS`. Default: `30`. |
| `--model-hold <MODEL_HOLD>` | How long the version before of a model stays up without callers once another one answers every call, in seconds. A test run may shorten it, and the entry of the switch in the changelog says so then. Env: `TENIR_MODEL_HOLD_SECONDS`. Default: `7200`. |
| `--listen <LISTEN>` | Where the endpoints listen. Env: `TENIR_LISTEN`. Default: `0.0.0.0:8080`. |
| `--engine-listen <ENGINE_LISTEN>` | Where the engine jobs' endpoints listen, apart from the others: an engine Job's pod may reach this port of the keeper and no other. Env: `TENIR_ENGINE_LISTEN`. Default: `0.0.0.0:8081`. |
| `--workdir <WORKDIR>` | Where the keeper keeps its working copy of the record. Env: `TENIR_WORKDIR`. Default: `/var/lib/tenir/record`. |
| `--argocd-namespace <ARGOCD_NAMESPACE>` | The namespace of the Argo CD that applies the record. Env: `TENIR_ARGOCD_NAMESPACE`. Default: `argocd`. |
| `--ax-endpoint <AX_ENDPOINT>` | AX's address, for the canary task and for AX's objects under `ax/`. Env: `TENIR_AX_ENDPOINT`. Default: `http://ax-server.ax-system.svc:8080`. |
| `--registry-endpoint <REGISTRY_ENDPOINT>` | Where pods reach a registry elsewhere than at its name, such as `localhost:5001=http://kind-registry:5000`. Env: `TENIR_REGISTRY_ENDPOINTS`, comma-separated. |
| `--pool-namespace <POOL_NAMESPACE>` | The worker pool whose log holds scenario runs' lines, as the worker-pool pack names it. Default: `tenir-workers`. |
| `--pool <POOL>` | The worker pool's name. Default: `tenir-workers`. |
| `--substrate-namespace <SUBSTRATE_NAMESPACE>` | Agent Substrate's namespace, where its router runs. Default: `ate-system`. |
| `--engine-model-secret <ENGINE_MODEL_SECRET>` | The Secret in the keeper's namespace with the engine's model: its `key`, its `url` and its `model`, and optionally its `provider`: `openai`, the default, for an endpoint that speaks OpenAI's API, or `anthropic` for Anthropic's Messages API, where an empty `url` means Anthropic's own. Without it the keeper runs no engine, and does all it does without one. Env: `TENIR_ENGINE_MODEL_SECRET`. |
| `--engine-keeper <ENGINE_KEEPER>` | The keeper as the engine's jobs reach it. Env: `TENIR_ENGINE_KEEPER`. Default: `http://tenir-keeper.tenir-system.svc:8081`. |
| `--releases <RELEASES>` | Where the keeper looks for newer releases of Tenir, as a registry repository. Without it, the one its own image comes from. Env: `TENIR_RELEASES`. |
| `--releases-auth <RELEASES_AUTH>` | A Docker configuration file whose credential lists that repository's tags, when it is private. Without it, the registry's pull credentials, where they have an entry for that repository's registry. Env: `TENIR_RELEASES_AUTH`. |
| `--registry-auth <REGISTRY_AUTH>` | A Docker configuration file with the read credentials of the charter's registry, read as a file alone: the keeper reads the placements' wraps, when it judges a commit on `main`, the declared images and, when its own image comes from that registry, the releases' tags with it. The `tenir` pack mounts it from the Secret of `--registry-read-secret`, which you make. Without it, or while the Secret is missing where `--registry-read` does not require it, the releases' credential, or none. It is looked for on each read, so a Secret that comes or changes later counts too. Env: `TENIR_REGISTRY_AUTH`. |
| `--registry-read <REGISTRY_READ>` | `required` when the charter or the install names the Secret of `--registry-auth`: the keeper then waits three minutes from its start for the file, and reads nothing from a registry while it is missing. Env: `TENIR_REGISTRY_READ`. |
| `--registry-read-secret <REGISTRY_READ_SECRET>` | The Secret in Tenir's namespace that holds `--registry-auth`: the charter's `registry.readSecret`, or else its `registry.pushSecret`. Env: `TENIR_REGISTRY_READ_SECRET`. Default: `tenir-registry-read`. |
| `--slack-token-file <SLACK_TOKEN_FILE>` | The token of Tenir's Slack process, from a mounted Secret. Without it, nothing asked for in Slack is prepared. Env: `TENIR_SLACK_TOKEN_FILE`. Default: `/var/run/secrets/tenir/slack-keeper/token`. |
| `--console-token-file <CONSOLE_TOKEN_FILE>` | The token of Tenir's console, from a mounted Secret. Without it, the console reads no matter, no log and no record, and nothing asked for in it is prepared. Env: `TENIR_CONSOLE_TOKEN_FILE`. Default: `/var/run/secrets/tenir/console-keeper/token`. |
| `--agent-token-file <AGENT_TOKEN_FILE>` | The token of the agent that answers in Slack, from a mounted Secret. Without it, the agent's questions on the engine's port are refused. Env: `TENIR_AGENT_TOKEN_FILE`. Default: `/var/run/secrets/tenir/agent/token`. |

The Deployment that `tenir install` prints and the record renders sets `TENIR_REGISTRY_ENDPOINTS` when `install` was given `--registry-endpoint`, `TENIR_REGISTRY_READ` when it was given `--registry-read` or a charter that names its `registry`, `TENIR_REGISTRY_READ_SECRET` with that charter, `TENIR_REGISTRY_AUTH` always, and none of the other flags, so the keeper runs with the defaults above. See [Upgrading](../guides/upgrading.md) for what `--releases` does.

```yaml
containers:
  - name: keeper
    image: ghcr.io/tenir-dev/tenir:0.9.0
    args: [keeper]
```

## `tenir onboard`

Take your own cluster, through a context of your kubeconfig, and a registry of yours, with a signed-in `gh` on this machine, to a task that Tenir keeps; `discover` first, which only reads. Tenir creates no cluster, no registry and no runner, and needs no Docker.

```text
tenir onboard [OPTIONS]
tenir onboard discover [OPTIONS]
tenir onboard next [OPTIONS]
tenir onboard status [OPTIONS]
tenir onboard down [OPTIONS]
tenir onboard guide
```

`tenir onboard discover` runs three probes together. They only read: `discover` changes nothing on the machine, the cluster or GitHub, and writes no state.

| Probe | What it reads |
| --- | --- |
| GitHub | Whether `gh` is signed in, and as whom; the token's scopes, of which onboarding needs `repo`, `read:org` and `workflow`; your account and the organisations you own; whether the owner's plan allows a ruleset on a private repository; and the record repository, or apps of the names onboarding gives them, when they are there already. Each request is a `GET`, with the token that `gh auth token` gives, which is never printed. |
| Cluster | The contexts of your kubeconfig, the one `--kubeconfig` names or the one `kubectl` reads, and, for the context `--context` names or else the current one, what [`tenir preflight`](#tenir-preflight) reports, through a client that can only read. It reads a context, never a provider: a cloud's cluster, k3s, or kind, k3d or minikube on a laptop is a context like any other. It also shows the size of the volume that Agent Substrate's database will ask for, with the flag that asks for less, `--database-volume-size`. |
| Registry | The registry `--registry` names, where Tenir pushes the images it builds: whether anyone may pull from it, as this machine sees it. It only pulls, as anyone, and never judges a registry by its kind: the cluster reaches it with the Secrets you make, which the step `preflight` checks. Tenir creates no registry. |

Each finding is `found`, `missing` or `choose`, or `unknown` when it could not be read. A `missing` says in one line how to fix it, and who does: you, before the steps that need it can run, or a step of `tenir onboard`. A `choose` names its default and the flag that changes it, such as `--owner` when you own organisations.

Then it prints the plan: the ordered steps to "kept", each marked `tenir`, which it does itself, `click`, one page on GitHub that it opens, or `choose`, a default from discovery that you may change with a flag: the owner, the repository's name, the cluster, as its context, and the team. On a machine with a signed-in `gh`, a context and a registry, the plan has 18 steps, four of them clicks. A step done is left out. This release can run every step of the plan.

`tenir onboard` runs the plan's steps in order, from where the last run stopped, and records each one as it ends, so a run that is stopped goes on from the step after the last one done. It stops at a step that waits on you, naming the fix, and at a step that fails, after its error. Either way it names the step and the file that keeps the steps done, and a run again goes on from that step. It records the four choices, reads your cluster through its context with preflight, creates the record repository and the two apps, pins Tenir's own image by its digest and checks your mirror when you name one, sets up the gate, installs Tenir on the cluster, keeps the context, and takes the sample task to "kept". It creates no cluster, no registry and no runner. `--stop-after` stops it after a step of your choice.

Before its first change on each side, the cluster's, which is installing Tenir, and GitHub's, it asks, once: at a prompt, or with `--yes` given beforehand, which only the person's word should pass. Without a prompt and without `--yes`, it stops there and says what it asks.

The step `preflight` reads the cluster through the context of your kubeconfig that `--context` names, or the current one, as `tenir preflight --context` does, with the registry that `--registry` names, read as anyone, and the registry's Secrets that `--push-secret`, `--read-secret` and `--pull-secret` name, each checked in `tenir-system` by its metadata alone. Without `--push-secret`, the push Secret is `tenir-registry-push`. When one of them is not there yet, the step prints the commands that make each, through your context, from a Docker configuration of yours whose `auths` hold the credentials you choose to give, and waits on you:

```bash
kubectl --context <context> create namespace tenir-system
kubectl --context <context> -n tenir-system create secret generic <name> --type=kubernetes.io/dockerconfigjson --from-file=.dockerconfigjson=<your Docker configuration>
```

Tenir reads no credential file and writes no registry Secret: you give each Secret the rights you choose. With `--snapshot-setting`, it judges Agent Substrate's settings for snapshots as `tenir preflight` does: met when `storage.snapshotLocation` is given and the Secret that `--snapshot-secret` names is in `ate-system`; without them, that check is unknown. When that Secret is not there yet, the step prints the two commands that make it, through your context, and waits on you:

```bash
kubectl --context <context> create namespace ate-system
kubectl --context <context> -n ate-system create secret generic <name> --from-env-file=<your file>
```

Make it, then run `tenir onboard` again. Tenir reads the Secret's metadata alone, never its keys. A state that the `tenir onboard` of 0.8.0 or 0.8.1 left with a bucket and its keys' file stops before the step `record` with the same commands, from that file, and the flags to give instead; once the record's charter names that bucket in the form of 0.8.0 and 0.8.1, the step `install` waits the same way for `ate-snapshot-store-keys`. It leaves nothing on the cluster, so it asks nothing. Until the record is made, it also says the size of the volume that Agent Substrate's database will ask for, that Tenir cannot know whether the quota on the cluster's disks allows it, and the flag that asks for less, `--database-volume-size`. A requirement not met is yours to meet: the step waits, with each one and `tenir preflight --context <context>`, which says what each needs, and a run again reads the cluster again. The state keeps the context, the kubeconfig `--kubeconfig` named, the registry, the mirror, the settings for snapshots, every Secret, by its name alone, the nodes' image credential provider and the volume of Agent Substrate's database among the choices, also when the step waits, so a run again needs no flags; every later step reaches the cluster through that context, with your own credentials.

The step `record` creates the private record repository through GitHub's API, as you, with `gh`'s token, and commits what [step 4 of onboarding by hand](../guides/onboarding-by-hand.md#4-write-the-record) makes: what `tenir init` writes from preflight's report on the cluster, with you as ops and as the first team, its shares, Tenir's bot, `tenir-<owner>[bot]`, the registry, its mirror and the Secrets that the step `preflight` found, in `registry`, the settings for snapshots that it judged, in `snapshotStorage`, the nodes' image credential provider, if you named one, in `imageCredentialProvider`, and the volume of Agent Substrate's database, if you named one, in `databaseVolume`. The gate's workflow is `tenir init`'s: it runs on GitHub's own runners, `ubuntu-latest`. Where the owner's plan has no environments on a private repository, as on a free personal account, the committed workflow names no `environment:`: GitHub makes an environment with no secret and no rule for a job that names a missing one, and its key is a secret of the repository there. It needs `gh`'s `workflow` scope, and keeps the preflight report it used in `onboard/<cluster>/preflight.json`.

The four clicks make the two apps from manifests. `tenir onboard` starts a listener on `127.0.0.1`, prints its address, and opens it in your browser when it can. From there GitHub's pages take you through four clicks: create `tenir-verify-<owner>`, install it on the record alone, create `tenir-<owner>`, install and authorise it, which also signs you in. Nothing is copied by hand: each app's key, client secret and webhook secret go to files in `onboard/<cluster>/`, readable by you alone, and the state keeps their paths. Each installation's ID is checked with the app's own key, and the app must be on the record alone. At the end, both apps' permissions are read back from GitHub against the [gate guide's](../guides/gate-setup.md). The sign-in goes into `login.json`, as `tenir login` keeps it.

The step `images` comes before `gate`, since the gate's first trial pulls Tenir's image. It copies nothing. It pins Tenir's own image by its digest, read as anyone, for the step `install`. With `--mirror`, it also checks that the mirror holds every image this release runs, under the digest the release pins, and Tenir's own under its tag: when some are not there, it names them and waits until you copy them in, with credentials of yours that may push there, such as with `tenir copy-images --to <mirror>`. It reads the mirror as anyone first. A mirror that asks this machine for a sign-in, such as an Artifact Registry repository, is read on the cluster instead, as the keeper reads it ([#268](https://github.com/tenir-dev/tenir/issues/268)): a Job `tenir-images-<suffix>` in `tenir-system`, through the context of your kubeconfig, runs Tenir's own image, which the cluster pulls from the mirror, and reads the other images there with the Secret of `--read-secret`, or else the push Secret, mounted as a Docker configuration, so no credential reaches this machine. When the cluster cannot pull Tenir's own image from the mirror, the step waits and gives kubelet's words: either the mirror lacks it, and you copy the images in, or the nodes cannot pull from the mirror. When the Secret cannot read an image, the step waits too, since the keeper, which reads the mirror with the same Secret, would wait for it. The Job is deleted once it ended. Tenir's own image is pinned by the digest of its copy in the mirror, or, when this machine cannot read that copy, by the digest of the image its release publishes, which `tenir copy-images` keeps; by its tag only when neither can be read, which the step's note says. Without `--mirror`, the cluster pulls every image from where the release pins it.

The step `gate` does what the gate guide's steps 2, 3, 6 and 7 do by hand: the `tenir-verify` app's IDs as the repository's variables, and `TENIR_IMAGE_REPOSITORY`, the repository Tenir's image comes from, tenir-dev's too, so that the gate judges with the image the cluster runs; the environment `tenir-verify`, which only the default branch may use, with the app's key as its secret, which `gh secret set` seals from the key's file; a read-only token for workflows, which cannot approve; and the ruleset `tenir-gate`, which requires `tenir/verify` from your `tenir-verify` app alone, where the owner's plan allows a ruleset on a private repository. Where it does not, as on a free personal account, it adds no ruleset and no environment, puts the key in a secret of the repository instead, and says so: the keeper enforces the gate there, and nothing that did not pass it reaches the cluster. No step asks for a paid plan. Then, as the guide's step 8, it opens a pull request that changes only the README, waits for its check on GitHub's runners, and checks that the check comes from your `tenir-verify` app and passes. It closes the pull request and deletes its branch once the check is posted; a run again checks one that a run before left open, or, when that one's gate run ended without the check, closes it and opens a new one. When the workflow ends without the check because it could not pull Tenir's image, the step says so; when the repository of Tenir's image lacks it, it says `Tenir's image <repository>:<version> is not there yet`, and a run again checks the image before it tries the gate again. The gate pulls Tenir's image from that repository, never from your mirror: it runs on GitHub's runners, and the digest is the same. Before the pull request, when Tenir's image or the registry of wrapped images asks this machine for a sign-in, it checks that the record's secret `TENIR_REGISTRY_AUTH` is set, the environment's where the plan has environments, else the repository's, and waits until you set it, with the command that does: `gh secret set TENIR_REGISTRY_AUTH --repo <owner>/<record> --env tenir-verify < <your read-only Docker configuration>`. The workflow joins it to its sign-in to pull Tenir's own image, and for nothing else: the keeper checks the workloads' images. Tenir sets no secret of its own. The state keeps the repository the gate named in `TENIR_IMAGE_REPOSITORY`. In a state that an earlier release saved after the gate and before the images, the step `images` goes on from there, and before it copies Tenir's image, a gate that named another repository, or that was set up before the state kept it, is told the one the cluster's image comes from.

The step `install` does what [step 7 of onboarding by hand](../guides/onboarding-by-hand.md#7-install-tenir-on-the-cluster) does, in your name, through the context of your kubeconfig that the step `preflight` read. It applies what `tenir install --charter` prints, with Tenir's image that the step `images` pinned, as `tenir install --apply` applies it, but with the real Secrets in place of the placeholders, from the state and the apps' key files: `tenir-github-app` for the keeper, which signs in as Tenir's app and counts the `tenir-verify` app's checks, and `tenir-record-repository` for Argo CD, which reads the record as the same app. It writes no registry Secret: the keeper reads the registry with the Secret you named with `--read-secret`, or else the push Secret, its Jobs push with the push Secret, and Tenir's service accounts in `tenir-system` name the one of `--pull-secret`, for kubelet's pulls of Tenir's own images. Before it applies anything, each of them must be there: preflight, judged again on each run, holds the step back until they are, as after `tenir onboard down`, and the fix of its finding `cluster.preflight` gives the `kubectl` commands that make each one missing. Agent Substrate's `atelet`, which pulls the tasks' images, never reads a pull secret: it pulls through the nodes' image credential provider, or anonymously, so a private registry needs the nodes' own credentials for the tasks. The step says in one line how the nodes pull. The keeper starts on them, and nothing is restarted by hand. It writes no Secret for the snapshot store: you made the one the settings name, and before it applies anything it waits until that Secret is there, in the same way, with the commands that make it. Any Secret that the cluster has already is left as it is. Then it waits, up to five minutes, until the keeper's Deployment is available, and keeps the keeper's Service, `tenir-system/tenir-keeper` on port 8080, for the step `context`.

The step `context` writes [the context beside the sign-in](#what-this-machine-keeps) from what the steps before made, so that `tenir whoami`, `tenir status`, `tenir accept` and the other commands need no variable afterwards. Without the keeper's Service yet, it writes the rest, and `tenir status` says what is missing. It also names the page of Tenir's app where Enable Device Flow is ticked, so that anyone else on the record can sign in with `tenir login`.

The step `sample` does what [steps 9 and 10 of onboarding by hand](../guides/onboarding-by-hand.md#9-declare-a-task) do, in your name: it makes the image of Tenir's sample agent, `echo`, pushes it to your registry as `<registry>/echo:1.0`, from the cluster, and declares it as the first team's workload, as `tenir declare` does. A Job in `tenir-system` makes it, with Tenir's own image and your push Secret mounted, so no credential leaves the cluster and none reaches this machine. Tenir makes the image itself, with no Docker: it follows [the build file](../../fixtures/agents/echo/Dockerfile) that the release carries. It reads the base image from Docker Hub without credentials, for the architecture of the cluster's nodes, which must all be of one, and checks every part of it against its digest before it pushes anything. On top it adds one layer with the agent's file, the labels and the entrypoint. When the push Secret may not push there, the step fails, names the Secret, and a run again tries again. Then it waits for Tenir's card on the declaration, since the draft it accepts is in the card, and accepts it as `tenir accept` does, waiting for the gate's verdict. A run again goes on from the declaration it finds open. The task is accepted once the record's `main` holds its file, so a `main` reset to its base, or a declaration reverted since, is declared again; what becomes of a branch of the declaration's name that is there already is said under [A branch that is there already](#a-branch-that-is-there-already).

The steps `build` and `placement` are the two approvals that the charter asks of ops, as [step 11 of onboarding by hand](../guides/onboarding-by-hand.md#11-approve-the-platform-build) gives them. The keeper builds the platform in one pull request, `Build the platform on <cluster>: N steps of M components`, and the gate judges it as needing ops. Once it merges and every step has passed its checks, the keeper ends the build in a pull request that passes alone, and the step `build` is done. While the build waits, the step says why when the cluster gives a reason, once for each thing that waits, with what to do: at once when waiting will not cure it, such as a volume refused for a quota, and after five minutes when it may pass by itself, such as a container that keeps crashing. It reads this from the keeper; when the keeper does not answer, the build goes on and the step says nothing of it. Then the keeper places the sample task in a pull request of its own, `Place <team>/echo on <cluster>`, which waits for ops too. Each approval is asked once its pull request is there, with its title, its link and what one approval covers, the changes the gate says wait for ops: at a prompt, or with `--approve` given beforehand, which only the person's word should pass. `--yes` gives neither. Without a prompt and without `--approve`, the run stops there and says what it asks; an approval you give on GitHub counts the same. Each goes to Tenir's own pull request of that kind alone, when all its files are under `platform/<cluster>/` or `changelog/<cluster>/`, in your name, with the sign-in the fourth click made, and at the head it read.

When a step of the build fails, the keeper undoes the build in a pull request that needs ops and opens a decision. `tenir onboard` shows it, with the step that failed and why, and asks for it at a prompt alone: `--approve` never gives it. Once the undo has merged, the run stops at its decision, which `tenir decide` answers; after a decision to build again, a run again asks for the new build's approval. `tenir onboard` approves nothing else: every other pull request that waits for ops, such as a change to the charter, is named, once, and left for ops.

The step `kept` waits until the sample task is kept, by the keeper's own rule read from the record's main branch: placed as it was accepted, and its latest proof ended `done`. A proof that failed ends the run with the keeper's reason. An entry of the changelog opened before the step `preflight` read the cluster is of an earlier cluster of the same name, and does not count. A file on the main branch that does not read stops the run, as it stops the keeper.

While a step waits for GitHub and nothing answers from there, such as when this machine's network drops, it says so in one line and goes on once GitHub answers. It gives up after ten minutes without an answer. A request that changes something is sent again only when its connection was never made. When no verdict of the gate is coming, the step says why, as `tenir status` does.

Run again, a step finds what it made and goes on. `tenir onboard down` removes from the cluster what `tenir install --uninstall` lists, through the context Tenir was installed through, after asking, or with `--yes`: Argo CD's applications and projects of the record, the Secret `tenir-record-repository` that Argo CD read it with, the keeper's right to pin them, the keeper's namespace, and its cluster-wide reader. So no key of Tenir's GitHub App stays in the cluster. A Secret `tenir-record-repository` for another repository stays, and it says so. The Secrets that you made in `tenir-system` go with that namespace, and it says so, by their names: a run again holds the step `install` back until you make the registry's again, and gives the commands that make them. It never deletes a cluster. What the record built on the cluster stays, as does Argo CD: [Uninstalling](../guides/uninstalling.md#remove-what-stays) says how to remove them.

Before it removes anything, `down` reads the cluster and the record's open pull requests and `platform.yaml`. When a failed first build waits to be undone, or a build, an upgrade, a removal or a change of settings is under way, or something of the platform is not ready, it says so first, with `--yes` too, and what to do to have it finished. When it cannot read the record, it says that. None of these stops it. Afterwards it says what was removed, what stays and whether that is ready, and what to do next. When Kubernetes takes more than two minutes to delete the namespace, it says that it is not gone yet; `tenir onboard` waits for that too before it installs. When a removal is refused part way, it says what went, and running it again goes on.

After `down`, the steps whose result lived in the cluster are undone: `images`, `install`, the keeper's Service that `context` kept, which leaves the context, and `kept`; `tenir onboard`, with `--cluster` on a machine that has onboarded several, then pins Tenir's image and installs Tenir again. The steps that the record shows stay done: the declaration, and the build and the placement it holds. The choices stay, among them the context and the registry. The record repository, its gate and the two apps stay on GitHub, for you to delete. A state that an earlier release left, when onboarding made a kind cluster and the gate's runner on this machine, is refused, with what to do: take them down with that release's `tenir onboard down`, move the state away, and onboard again with `--context`.

What is done and what was chosen are kept in `~/.config/tenir/onboard/<cluster>.json`, beside `login.json`, readable by you alone; `$TENIR_HOME/onboard/` when `TENIR_HOME` is set. The apps' keys go into files in `onboard/<cluster>/` beside it, and the state holds their paths: never a key, a token or a client secret, and it refuses to write a state that holds one. The registry's Secrets are kept by their names; Tenir reads none of them, so a Secret you replace serves the next step. A choice changes with its flag until the step that depends on it is done: the owner, the repository and the team until the record repository is created; the registry, its mirror, its Secrets and the settings for snapshots until the record's charter names them, then in a pull request to the charter; the nodes' image credential provider until the record repository is created; the context until Tenir is installed through it, then `tenir onboard down` first. Another `--image-repository` sets the gate up again and pins Tenir's image anew, until Tenir is installed.

`tenir onboard next` gives the one step to do now, for an agent that remembers nothing between two calls: what it is, who does it (`tenir`, a `click` on GitHub, or a `choose` that the run takes with its default unless its flag changes it), the command that runs it, and why. When the step waits on you first, it says what for, and the command to run once you have done it: your click on the page that `tenir onboard` opens; your fix of a finding, with the fix; your word for what the step asks, then `tenir onboard --yes`; or your approval of the build or the placement, on GitHub or with `tenir onboard --approve build` or `--approve placement`. `tenir onboard status` gives every step, each `done` with when and its note, `next`, or `to do`, and the next step as `next` gives it. Both only read, as `discover` does; `--json` prints the same as JSON.

`tenir onboard guide` prints what a coding agent follows to take you through onboarding: the commands it runs, what it asks you, and the rules it keeps, such as passing `--yes` and `--approve` only on your word and never reading a key's file. It changes nothing. It is part of the binary, so it always matches the release. To have an agent do it, give it the install line, then the words "run `tenir onboard guide` and follow it".

Its exit status says to an agent what comes next: 0 when done, 1 when something failed, and 2 when it waits on you. `next` and `status` exit with 0 when the next step is the run's to do, or every step is done, and 2 when it waits on you. `discover` exits with 0 when nothing waits on you, and 2 when something missing is yours to fix. `tenir onboard` exits with 0 once every step is done, 2 when it stops at a step that waits on you, such as a requirement of the cluster not met, and 1 when a step fails, such as a proof that fails, or this release cannot run it. With `--json`, `stopped.reason` says which: `waits`, `failed` or `not-built`. `tenir onboard down` exits with 2 when it waits for your word.

| Flag | Meaning |
| --- | --- |
| `--cluster <CLUSTER>` | The cluster's name in the record. Default: the one onboarding that has steps left on this machine, else the current cluster, else `tenir`. A cluster that Tenir was taken off is not picked on a machine that has onboarded another: name it to put Tenir back. `tenir onboard down` needs it on a machine that has onboarded several. |
| `--for <WHAT>` | What the cluster is for: `tasks` or [`models`](#a-cluster-for-models). Default: the one chosen before, or `tasks`. At a prompt, and without `--yes`, `tenir onboard` asks once where the cluster has nodes with GPUs. |
| `--gpu-nodes <KEY=VALUE>` | The label of the nodes with GPUs, such as `cloud.google.com/gke-accelerator=nvidia-l4`, where none is there yet. It goes with `--gpu-memory`, `--gpus-per-node`, `--cpu-per-gpu` and `--memory-per-gpu`, such as `23034Mi`, `1`, `6` and `19Gi` for one L4, and the five stand for what the nodes say. |
| `--gpu-memory <[TYPE=]SIZE>` | The memory of one GPU as `nvidia-smi --query-gpu=memory.total --format=csv` shows it on the node, not as the GPU is sold. Needed too where a node does not report it. Name each type where there are several, such as `nvidia-l4=23034Mi`. |
| `--context <CONTEXT>` | The context of your kubeconfig that Tenir is installed through: any cluster you may install on, such as a GKE cluster, k3s, or kind on your laptop. Tenir creates no cluster. Default: the one chosen before, or the kubeconfig's current context. |
| `--kubeconfig <FILE>` | The kubeconfig that holds the context. Default: `$KUBECONFIG`, or `~/.kube/config`, as kubectl reads them. |
| `--owner <OWNER>` | The record's owner: your GitHub account or an organisation you own. Default: the first of them whose plan has rulesets on private repositories, your account first. |
| `--record <OWNER/NAME>` | The record repository on GitHub, which onboarding makes: its name, or its owner and its name. Default: `tenir-record`. |
| `--team <TEAM>` | The first team, which the sample task is for. Default: `growth`. |
| `--registry <REGISTRY>` | The registry path Tenir pushes the images it builds to, the teams' wrapped images and the sample's, such as `registry.example.com/acme/agents`: one you run or rent, which the cluster's pods can reach. The charter names it in `registry.wraps`. A cluster [for models](#a-cluster-for-models) needs one only beside `--mirror`. Default: the one chosen before. |
| `--mirror <PATH>` | A registry path that every pack image is pulled from, under the digest the release pins, such as `registry.example.com/acme/mirror`. You copy the images in, with `tenir copy-images --to` if you like; the step `images` checks that they are there. The charter names it in `registry.mirror`. Without it, each image is pulled from where the release pins it. Default: the one chosen before. |
| `--push-secret <NAME>` | The Secret you made in `tenir-system`, of type `kubernetes.io/dockerconfigjson`, that the keeper's Jobs push to the registry with. Tenir checks that it is there and never reads it. Default: the one chosen before, or `tenir-registry-push`. |
| `--read-secret <NAME>` | A Secret of the same kind that the keeper reads the registry with. Without it, the push Secret. Default: the one chosen before. |
| `--pull-secret <NAME>` | A Secret of the same kind that Tenir's service accounts name for kubelet's pulls. Agent Substrate's `atelet` never reads it: the tasks' images are pulled through the nodes' image credential provider, or anonymously. Default: the one chosen before. |
| `--registry-endpoint <URL>` | Where the cluster's pods reach the registry when not at its own name, such as `http://registry.internal:5000` for a registry this machine reaches at `localhost:5021`: the step `install` tells the keeper, as `tenir install --registry-endpoint` does, and the keeper and its Jobs read and push there, while the images keep the registry's own name. A bare `<host>:<port>` is reached over https. Given for this run alone. |
| `--snapshot-setting <KEY=VALUE>` | One of Agent Substrate's storage settings, under the installer's own name: `storage.snapshotLocation`, which is needed, such as `s3://acme-snapshots/`, the other `storage.*` settings, and `gcp.projectID`. The step `preflight` judges them, and the step `record` passes them on in the charter's `snapshotStorage`. Every cluster needs a store, kind's too. Repeat it for each. Default: the ones chosen before. |
| `--snapshot-plugin-env <NAME=VALUE>` | One variable of the object-store plugin's environment, such as `ATE_STORAGE_BACKEND=s3` and `AWS_ENDPOINT_URL=<url>`. Without any, the plugin's default backend; [Agent Substrate's operator guide](https://github.com/agent-substrate/substrate/blob/v1.0.1/docs/guides/operator-install.md#snapshot-storage) says which it speaks. A name that looks like a credential, such as `AWS_SECRET_ACCESS_KEY`, is refused, since the charter holds it in the clear: keys go in the Secret. So is an `LD_` variable. Repeat it for each. Default: the ones chosen before. |
| `--snapshot-secret <NAME>` | A Secret you make in `ate-system`, whose keys become the plugin's environment too, such as an S3 store's `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`. The step `preflight` waits until it is there, and prints the commands that make it, from a file of plain `NAME=value` lines with no quotes and no `export`. The settings given are kept, so a run again needs no flags. Tenir never reads it. Default: the one chosen before. |
| `--image-credential-provider-config <PATH>`, `--image-credential-provider-bin-dir <PATH>` | How the nodes sign in to your registry: the config file of their image credential provider, and the folder of its plugins, both as paths on the nodes. Needed when your registry asks the nodes to sign in. Give both or neither. On GKE, for example, they are `/etc/srv/kubernetes/cri_auth_config.yaml` and `/home/kubernetes/bin`. The step `record` writes them to the charter's `imageCredentialProvider`, so the first build has them. They can change until then. Default: the ones chosen before. |
| `--database-volume-size <SIZE>`, `--database-storage-class <CLASS>` | The volume of Agent Substrate's database: its size, such as `100Gi`, which a cloud's disk quota must allow, and the StorageClass it is made from. The step `preflight` judges them, and the step `record` writes them to the charter's `databaseVolume`, so the first build makes the volume so. They can change until then: Agent Substrate makes the volume once. Default: the ones chosen before, or `500Gi` from the cluster's default StorageClass. |
| `--image-repository <REPOSITORY>` | The repository Tenir's own image is pulled from, under this release's tag: the step `gate` names it to the gate's workflow, and the step `images` pins Tenir's image from it, by its digest. Another one serves a build of Tenir published before its release. Its variable is `TENIR_IMAGE_REPOSITORY`. Default: `ghcr.io/tenir-dev/tenir`. |
| `--yes` | Agree beforehand to what onboarding asks before its first change on each side: installing Tenir on the cluster, and taking it off with `down`; creating the record repository on GitHub, and its gate. It gives none of the approvals that `--approve` names. Pass it only on the person's word. |
| `--approve <WHAT>` | Approve beforehand, in your name as ops, what onboarding otherwise asks once its pull request is there: `build`, the platform's first build, and `placement`, the sample task's placement, such as `--approve build,placement`. Each goes to Tenir's own pull request of that kind alone, when all its files are under `platform/<cluster>/` or `changelog/<cluster>/`. The undo of a failed build is always asked. Pass it only on the person's word. |
| `--api <API>` | GitHub's API. Default: `https://api.github.com`. |
| `--github <GITHUB>` | GitHub, whose pages make and install the two apps. Default: `https://github.com`. |
| `--stop-after <STEP>` | Run the steps up to this one, and stop once it is done, such as `record`. `tenir onboard` then exits with 0. |
| `--json` | Print JSON: for `discover`, the findings, the plan and what each probe read; for `tenir onboard`, the steps it did and where it stopped. |

```bash
tenir onboard discover --context lab --registry registry.example.com/acme/agents
tenir onboard discover --owner acme --json
tenir onboard --context k3s-lab --registry registry.example.com/acme/agents \
  --push-secret acme-registry-push --read-secret acme-registry-read
tenir onboard --yes
tenir onboard --yes --approve build,placement
tenir onboard down
tenir onboard guide
```

### A cluster for models

This release serves no model yet, so `--for models` says so and changes nothing. Once models are ready, it goes like this:

```bash
tenir onboard --for models --context <context>
```

It takes the same steps up to `context`, with nothing of tasks: no snapshot store, no node credentials for sandbox images, no volume for Agent Substrate's database and no sample. It asks for no registry either, since Tenir pushes nothing for a model. To pull every image from a mirror, give `--mirror`, with `--registry` beside it: the step `images` then waits for the images that models need, and for none of tasks. Tenir builds what models run on when the first model is accepted.

- **The GPUs come from the nodes.** The charter's `gpus` gets each type by its label, the memory that the node reports, how many a node has, and the CPU and memory that go with each one, after what the system's pods hold there. Every node that takes a model's pod counts, also one with fewer GPUs than the largest. The others are named, with why. Where no other node takes pods, Tenir's own keep their room beside the GPUs, and onboarding says when that leaves less memory than Tenir counts on for a model's server. The same checks as [`tenir preflight`](#tenir-preflight) judge it before anything is written.
- **You are asked only for what no node says:** the memory of a GPU, where a node does not report it, with a command that reads it, or the nodes themselves, where there are none yet. Without a prompt, or with `--yes`, the run waits and names the flags. Give a flag again to correct what it said.
- **The first team gets the GPUs that are there now.** Change `allocations.<team>.gpus` in the charter to give it fewer.
- **Models' files are kept on the cluster** where a StorageClass has volumes that many nodes can mount: the charter names it in `checkpoints.storageClass`. Without one, each server downloads its model itself, while it holds its GPUs.
- **It ends with what Tenir could not check,** how to check each, and the line that declares a first model, an open one that fits the GPUs found. After it, the team says on the model's card who calls it and how much, and ops approves what models run on.

To run tasks on the cluster later, open a pull request that adds `{ type: task, sandbox: gvisor }` to the charter's `mayRun`, a `draft` to its `allocations`, its `snapshotStorage` and its `registry`, and raises the team's own `cpu`, `memory` and `atOnce`, which start at the least.

## `tenir pin`

Keep a component at a version, in your name; ops only.

```text
tenir pin [OPTIONS] --cluster <CLUSTER> <COMPONENT> <VERSION>
```

It opens a pull request that adds the pin to the charter's `pins`, editing the charter's text in place. While the pin holds, Tenir does not move the component to a version other than the pin's. A pin holds a component back; it does not move it to the pinned version. See [Pinning and holding](../guides/upgrading.md#pinning-and-holding).

| Argument or flag | Meaning |
| --- | --- |
| `<COMPONENT>` | The component, by its pack's name: `agent-substrate`, `argo-cd`, `ax`, `tenir` or `worker-pool`. |
| `<VERSION>` | The version or commit it stays at. |
| `--until <DAY>` | The last day it stays there, as `YYYY-MM-DD`. |
| `--reason <REASON>` | Why. |
| `--cluster <CLUSTER>` | The cluster whose charter changes. |
| `--as`, `--record`, `--api`, `--token`, `--dir` | See [Acting in your name](#acting-in-your-name). |

Who may use it: ops only.

```console
$ tenir pin ax 28c414720e32 --cluster lab --until 2027-01-31 --reason "Stay on the commit our scenarios passed on"
On lab, in the record acme/record, as avery.
ax is not pinned yet. To pin it at 28c414720e32 until 2027-01-31, merge #43: https://github.com/acme/record/pull/43
Until then Tenir can still change ax. Merge #43 yourself once the gate has passed.
```

When the charter pins it so already, it says that and opens nothing. A pin of the same component at another version, or until another day, is refused while the first stands: change or delete that one in the charter first.

## `tenir preflight`

Read what a cluster offers and judge it against what the platform needs.

```text
tenir preflight [OPTIONS]
```

It only reads. For each requirement of each pack in this release but the five that only models need, or, with `--charter`, of each pack that the workload types in the charter's `mayRun` need, and of the registry for every type, it reports `met`, `not met` or `unknown`, with the source upstream gives for the requirement. It also reports the GitOps engine it found and any part of the platform already on the cluster. It exits with status 1 when a requirement is not met, 66 when it cannot read what to judge, and 0 otherwise. A requirement it cannot check, such as a feature gate that the API does not show, is `unknown`. So is a volume that a database will ask for: the cluster shows its StorageClass, never whether the quota on its disks allows the size. Once Agent Substrate or AX runs, its volume is made and the requirement is met. The last line counts each verdict and names what Tenir could not check, which you check yourself.

The packs' `room` requirements are judged together, as one requirement, `platform/room`: the nodes that take pods must have free what those packs' pods request and what the worker pool's workers request. The door's pods and the agents' session drivers are not counted. With `--charter`, the worker pool is the one its allocations make room for: one worker for AX's canary, one for each run a team's allocation allows at once, and one for each of the draft's. When the charter lets agents run, the count is an estimate from the charter's `atOnce`, and the finding says so: the planner counts each accepted agent's own `atOnce`, so agents with many small sessions need more workers than the charter says. Each worker fits a run as Tenir drafts it from a trial under the draft allocation, the draft's CPU and up to 1.5 times its memory, with room for its sandbox, and is at least 500m and 512 MiB. Without it, the pool is counted at its least, one worker of 500m and 512 MiB for AX's canary, and the finding says that the charter's allocations add more. The parts of the platform it finds already running, which it lists under `Platform already there`, are left out of the sum: their pods' requests are among those on the nodes already. [Packs](packs.md#room-for-the-whole-platform) says how the parts add up.

With a `--charter` that allows models, it also reads the cluster's cert-manager and KServe, and says of each whether Tenir uses it or why it cannot. One line, `For models`, names what Tenir would install on that cluster for them, what each brings, what is there already, and what it would use of the cluster's. Where something is in the way, the line says what, and names no install. It ends with KEDA, which comes with the first model that may have more than one copy: that it comes then, that the cluster's own is used, or what is in its way, such as another Service that answers for the cluster's external metrics. Where the cluster has no default StorageClass, it says that the charter can name a Prometheus of the cluster in `mustReuse.prometheus` instead.

It then checks what the charter says of the GPUs, for each type under `gpus`:

| Requirement | Met when |
| --- | --- |
| `<type>/gpu-nodes` | A node has the labels in `nodes`, reports at least `perNode` of `nvidia.com/gpu`, and takes a model's pod, which tolerates the taint `nvidia.com/gpu` alone. A node with fewer GPUs is for servers that ask for no more. A node that shares its GPUs by time-sharing, MPS or MIG is not counted: a model needs whole ones. A node that is not ready yet is `unknown`. So is a type without any node, since a node pool may add one on demand; the GPU nodes that no type describes are then named, with the labels that would select them. |
| `<type>/gpu-room` | One of the nodes counted has the CPU and memory that go with its GPUs, after what its system pods request. |
| `<type>/gpu-memory` | `memory` is no more than the nodes report in the label `nvidia.com/gpu.memory`. An L4, sold as 24 GB, has about 22.5 GiB. |
| `<type>/gpu-driver` | CUDA 13.0 runs there: NVIDIA's driver is 580.65.06 or newer, and the GPU is not older than compute capability 7.5. |
| `<type>/gpu-share` | Always. It gives the GPUs that the teams may hold, those that the nodes have now, and how many of these pods hold. |

The memory, the driver's version and the compute capability come from the labels of NVIDIA's GPU feature discovery, and the driver's version from GKE's annotations too. Where a node does not say its memory or its driver, that is `unknown`, and the line says how to look. Tenir installs neither the driver nor the device plugin.

Three more requirements are about all models:

| Requirement | Met when |
| --- | --- |
| `models/amd64-node` | An amd64 node takes pods that tolerate no taint. The load generator that measures a model is built for amd64 alone. |
| `models/network-policy` | The cluster runs a network plugin that enforces NetworkPolicies: Cilium, GKE Dataplane V2, Calico, Canal, Antrea, Azure Network Policy Manager, or kindnet from kind v0.24 on. Any other is `unknown`. Where nothing enforces them, nothing keeps other pods from a model's server. |
| `models/storage-class` | The class that `checkpoints.storageClass` names makes ReadWriteMany volumes, as its provisioner says: Filestore, Amazon EFS, Azure Files, NFS or CephFS. Google's, Amazon's and Azure's disks are not met. Any other provisioner is `unknown`. |

This release serves no model yet, so no charter gets any of this.

Of the store for snapshots, it checks what it can judge without knowing the store, and never refuses one for its kind. With `--snapshot-setting`, or with `--charter` and its `snapshotStorage`, the check is met when `storage.snapshotLocation` is given and the Secret that `--snapshot-secret` names, if any, is in Agent Substrate's namespace: the one its pack names, `ate-system`, which a new install takes. A `platform.yaml` that later sets the pack's `namespace` to another moves the sidecars there, and their Secret must be there too: preflight does not read `platform.yaml`. It reads that Secret's metadata alone, never its keys, so the context needs to read Secrets there. A Secret named and not there is not met; nothing given is unknown, and says what to give. The first snapshot that Agent Substrate writes proves the store works.

Of the registry, it checks what the user set up, and never refuses one for its kind. With `--registry`, or with `--charter` and its `registry`, the check `ax/registry` is met when the Secrets named are in Tenir's namespace, `tenir-system`: the push Secret, `tenir-registry-push` unless `--push-secret` names another, and the read and pull Secrets when they are named. It reads their metadata alone, never their data, so the context needs to read Secrets there. A Secret named and not there is not met, and says to make it, of type `kubernetes.io/dockerconfigjson`, with the rights you choose. It also asks the registry for a pull as anyone, and says what it answered, which never decides: a registry that asks for a sign-in gets it from the Secrets. Nothing named is unknown, and says what to give.

| Flag | Meaning |
| --- | --- |
| `--kubeconfig <KUBECONFIG>` | The kubeconfig to read the cluster through. Without it, the one `kubectl` would use. |
| `--context <CONTEXT>` | The context in the kubeconfig. Without it, its current context. |
| `--registry <PATH>` | The registry path Tenir pushes wrapped images to, as the charter's `registry.wraps` names it, such as `registry.example.com/acme/agents`. Preflight asks it for a pull as anyone, which never decides. |
| `--push-secret <NAME>` | The Secret in `tenir-system` that the wrap Jobs push with, as the charter's `registry.pushSecret` names it. Preflight checks that it is there and never reads it. Default: `tenir-registry-push`. Needs `--registry`. |
| `--read-secret <NAME>` | The Secret the keeper reads the registry with, as `registry.readSecret` names it, checked in the same way. Needs `--registry`. |
| `--pull-secret <NAME>` | The pull secret that Tenir's service accounts name, as `registry.pullSecret` names it, checked in the same way. Needs `--registry`. |
| `--snapshot-setting <KEY=VALUE>` | One of Agent Substrate's storage settings, as the charter's `snapshotStorage.settings` holds it, such as `storage.snapshotLocation=s3://acme-snapshots/`. Repeat it for each. |
| `--snapshot-plugin-env <NAME=VALUE>` | One variable of the object-store plugin's environment, as `snapshotStorage.plugin` holds it. Preflight checks its name and value, and nothing more. Repeat it for each. Needs `--snapshot-setting`. |
| `--snapshot-secret <NAME>` | The Secret in `ate-system` that `snapshotStorage.secret` names. Preflight checks that it is there. Needs `--snapshot-setting`. |
| `--database-volume-size <SIZE>` | The size of Agent Substrate's database volume, as the charter's `databaseVolume` names it, such as `100Gi`. Preflight says it, and cannot know whether the quota on the cluster's disks allows it. Without it, `500Gi`. |
| `--database-storage-class <CLASS>` | The StorageClass of Agent Substrate's database volume, as the charter's `databaseVolume` names it. The check is not met when the cluster lacks this class, and it needs no default class. Without it, the cluster's default. |
| `--charter <FILE>` | The charter to judge with, such as `charter/lab.yaml`, read as the gate reads it. Preflight judges the packs that the workload types in its `mayRun` need, and the registry for every type. It counts the worker pool that its allocations make room for in `platform/room`, and judges its `databaseVolume`, its `registry` and its `snapshotStorage`, each in either form: for the older `mustReuse.registry`, the Secret it checks is `tenir-registry-push`; for a bucket in the form that 0.8.0 and 0.8.1 write, the Secret it checks is `ate-snapshot-store-keys`. It cannot be combined with `--database-volume-size`, `--database-storage-class`, the `--snapshot-*` flags or `--registry`. |
| `--observations <FILE>` | Judge observations saved from an earlier run instead of reading the cluster. It cannot be combined with `--kubeconfig`, `--context`, `--registry`, `--snapshot-setting`, `--snapshot-plugin-env` or `--snapshot-secret`. |
| `--json` | Print the report as JSON. [`tenir init --from-preflight`](#tenir-init) reads this form. |

```bash
tenir preflight --context lab --registry registry.example.com/acme/agents --push-secret acme-registry-push \
  --snapshot-setting storage.snapshotLocation=s3://acme-snapshots/ --snapshot-secret acme-snapshot-keys
```

## `tenir release`

Let Tenir change a held cluster again, in your name; ops only.

```text
tenir release [OPTIONS] --cluster <CLUSTER>
```

It opens a pull request that sets the charter's `state` back to `active`. Until you merge it, Tenir stays held. Once it has merged, the keeper goes on from where it stopped, from its next pass.

| Flag | Meaning |
| --- | --- |
| `--cluster <CLUSTER>` | The cluster whose charter changes. |
| `--as`, `--record`, `--api`, `--token`, `--dir` | See [Acting in your name](#acting-in-your-name). |

Who may use it: ops only.

```console
$ tenir release --cluster lab
On lab, in the record acme/record, as avery.
Tenir is still held on lab. To release it, merge #44: https://github.com/acme/record/pull/44
Until then it changes nothing there. Merge #44 yourself once the gate has passed.
```

When Tenir is not held there, it says so and opens nothing: `Tenir is not held on lab, so there is nothing to release.`

## `tenir render`

Render a cluster's generated tree from a record.

```text
tenir render [OPTIONS] --cluster <CLUSTER>
```

It renders `platform/<cluster>/` from the record's sources, with the same renderer the keeper and the gate use. Without `--out`, it writes into the record and removes generated files that no longer render. It exits with status 0 when the tree is written, and 1 when it cannot be.

| Flag | Meaning |
| --- | --- |
| `--cluster <CLUSTER>` | The cluster whose tree to render. |
| `--dir <FOLDER>` | The folder that holds the record. Default: `.`. |
| `--out <OUT>` | Write the tree under this directory instead of into the record, where it replaces the generated files that are there. |
| `--copies` | Print the images to copy into the charter's registry, `from to` on each line, instead of rendering. It lists the images of the components that the record's platform file names. |

```bash
tenir render --cluster lab --out /tmp/lab-tree
```

## `tenir retire`

Retire a workload, in your name; a placed agent that serves is not taken off yet.

```text
tenir retire [OPTIONS] <WORKLOAD>
```

It opens a pull request that deletes the workload's files. For a task, once it merges, the keeper takes the workload off the platform: its AX objects and its CronJob go.

For an agent that serves its callers, it opens the same pull request, and nothing takes the placed agent off: the pull request's description and what `tenir retire` prints say so. The gate lets the pull request merge, since it deletes only the workload's files, the agent keeps serving its callers, and its status says "its removal waits for retiring to be built, so the agent stays placed as it was accepted". Retiring an agent that serves is not built yet.

An agent still tried before it serves comes off as a task does: once its files are gone, Tenir opens a pull request of its own that takes its entry off, which the gate allows. An agent accepted and not placed has nothing placed to take off.

For a model, it says first what goes, what comes back and who still calls it, and the pull request's description says the same. The keeper counts the calls of 24 hours from Prometheus. Its numbers know which calls a model answered, and how many of those failed, and not which caller made them, so the callers that may call it are named beside the count. A call that was refused before a server saw it, for lack of room or by the door itself, is known for all models together alone, as is one for the list at `/v1/models`, and those are named apart. A call whose caller left before an answer is counted nowhere. Where there is no Prometheus, or it has no count of calls by model, or the keeper does not answer or keeps another cluster than the record's, it says that nobody can tell, and opens the pull request all the same. Why the keeper gave no answer is on standard error.

| Argument or flag | Meaning |
| --- | --- |
| `<WORKLOAD>` | The workload, as `<team>/<name>`. |
| `--keeper <URL>` | For who still calls a model. See [Through the keeper](#through-the-keeper). |
| `--cluster`, `--as`, `--record`, `--api`, `--token`, `--dir` | See [Acting in your name](#acting-in-your-name). |

Who may use it: a member of the workload's team.

```console
$ tenir retire growth/notes-agent
On lab, in the record acme/record, as avery.
growth/notes-agent is not retired yet. To retire it, merge #45: https://github.com/acme/record/pull/45
Until then it stays as it is. Merge #45 yourself once the gate has passed.
```

```console
$ tenir retire growth/answers
On lab, in the record acme/record, as avery.
What goes: version 5e4673b0, which serves on 1 copy; its address https://door.tenir-models.svc/growth/answers/v1; and the volume of 160Gi with its files.
What goes for a task or an agent: the address by which they call it, https://workloads.tenir-models.svc/growth/answers/v1.
What comes back: 1 × nvidia-h100-80gb, to growth's share.
Who still calls it: 12,480 calls were answered, 240 with a server error, in the 24 hours up to 14:20 UTC on 2026-12-25, the last one at 14:05 UTC on 2026-12-25. The numbers do not say whose they were. The door answered or refused 2,310 more calls, and no number says for which model. These may call it: support/triage, pod:helpdesk/web.
What they read then: for 30 days, that it was retired, and to ask growth which model takes its place.

growth/answers is not retired yet. To retire it, merge #46: https://github.com/acme/record/pull/46
Until then it stays as it is. Merge #46 yourself once the gate has passed.
```

## `tenir login`

Sign in through the `tenir` GitHub App's device flow.

```text
tenir login [OPTIONS]
```

It prints a page and a code to enter there, and waits until you have signed in on GitHub. It says which clusters the sign-in is for. The sign-in is kept in `~/.config/tenir`, readable by you alone, and renewed with its refresh token when it expires. A sign-in belongs to one app, so a cluster whose record has another app keeps its own beside it. A record that you set up by hand does too: a command that goes to it uses the sign-in through the app that `TENIR_GITHUB_CLIENT_ID` names, and `tenir login` in that shell signs you in for it. You act as yourself: what you may do comes from the charter's `people`, by the login GitHub gives. The `tenir` app must have its device flow turned on; [setting up the gate](../guides/gate-setup.md) does that.

| Flag | Meaning |
| --- | --- |
| `--cluster <CLUSTER>` | The cluster to sign in for: one that `tenir whoami` lists. Without it, the current one. |
| `--client-id <CLIENT_ID>` | The Client ID of the `tenir` GitHub App. Env: `TENIR_GITHUB_CLIENT_ID`, which counts only without `--cluster`. Without either, the one this machine knows for the cluster. With `--cluster`, another app than the one this machine knows is refused. An app that `tenir onboard` made has its device flow off until Enable Device Flow is ticked on its settings page, which `tenir onboard` names. |
| `--github <GITHUB>` | GitHub, where the device flow runs. Default: `https://github.com`. |
| `--api <API>` | GitHub's API, which names the person. Default: `https://api.github.com`. |

```bash
export TENIR_GITHUB_CLIENT_ID=<the tenir app's Client ID>
tenir login
```

## `tenir logout`

Sign out: remove the sign-ins this machine keeps.

```text
tenir logout [OPTIONS]
```

It removes every sign-in and says `Signed out.`, or `You were not signed in.` The clusters stay known.

| Flag | Meaning |
| --- | --- |
| `--cluster <CLUSTER>` | Sign out of this cluster alone, and of those that share its app. For the current cluster, that includes a sign-in through an app that this machine does not know, which its commands would use. |

```bash
tenir logout
```

## `tenir whoami`

Who this machine is signed in as, which clusters it knows, and where a command goes that names none.

```text
tenir whoami
```

A sign-in whose token has expired is renewed first, with its refresh token, and with the app's client secret when this machine knows its file. Without a sign-in it lists the clusters all the same, then fails with the command that signs you in, such as `tenir login --cluster lab`.

```console
$ tenir whoami
Signed in as avery.
A command that names no cluster goes to lab.

CLUSTER  RECORD         KEEPER                        SIGNED IN
lab      acme/record    through the context k3s-lab   as avery
prod     acme/prod      through the context gke-prod  no: tenir login --cluster prod
```

When `TENIR_RECORD_REPOSITORY` or `TENIR_KEEPER` is set in the shell, it says what that changes.

## `tenir use`

Choose the cluster that a command goes to when it names none.

```text
tenir use <CLUSTER>
```

It changes only what this machine keeps. The cluster before it stays known, with its sign-in, and the last line goes back to it.

| Argument | Meaning |
| --- | --- |
| `<CLUSTER>` | The cluster, by its name in the record: one that `tenir whoami` lists. |

```console
$ tenir use prod
A command that names no cluster goes to prod now, with the record acme/prod.
To go back: tenir use lab
```

## `tenir run`

Start a run of a workload, through the keeper.

```text
tenir run [OPTIONS] <WORKLOAD>
```

It asks the keeper to start a run from the workload's CronJob, as a Job in the team's runs namespace. That is a task's. An agent has no CronJob: for one, the keeper answers 404, `growth/notes is not placed on this cluster`, and starts nothing. An agent serves callers, and a caller starts its sessions by calling it: see [your first agent](../guides/first-agent.md#5-call-it). The keeper starts none while the charter is held or the workload's runs are paused, by a decision answered `pause` or by a change of the platform that pauses every run. It also starts none before it has read the record, and none while a run of the workload is going. Each refusal says why.

| Argument or flag | Meaning |
| --- | --- |
| `<WORKLOAD>` | The workload, as `<team>/<name>`. |
| `--cluster`, `--keeper` | See [Through the keeper](#through-the-keeper). |

```bash
tenir run growth/notes-agent
```

## `tenir runs`

List a workload's recent runs and their results, through the keeper, and the runs of its latest proof.

```text
tenir runs [OPTIONS] <WORKLOAD>
```

A task's own runs come first: those its schedule starts, and those `tenir run` asks for. An agent has no runs of its own: for one, `tenir runs` lists none. Then come the runs of its latest proof, each marked as the proof's, with its scenario and whether it passed. They are the runs that kept it, and they are not its own. The keeper reads the proof from its changelog entry in the record.

A workload that Tenir has just kept may not have run on its own yet. Then the first line says so, and names its proof:

```text
On lab, growth/echo has not run on its own yet. Its proof passed on 2026-11-30 at 09:29:21Z: says-its-goal, 2 of 2 runs.
```

| Argument or flag | Meaning |
| --- | --- |
| `<WORKLOAD>` | The workload, as `<team>/<name>`. |
| `--cluster`, `--keeper` | See [Through the keeper](#through-the-keeper). |
| `--log <RUN>` | Print the end of the log of this run of the workload's own, as the task printed it: at most 20 lines and 4 KiB, through the secret filter, with the runner's record of the exit last. `<RUN>` is the run's name, as `tenir runs` lists it. On a terminal, control characters show as `^[` and the like. [What a run's log holds](upstream.md#what-a-runs-log-holds) says which lines cannot come back as they were printed. |
| `--json` | Print the same as JSON: `{"workload", "runs", "proof"}`, where `runs` are the workload's own runs and `proof` is its latest proof, with each scenario and its runs, or `null`. |

```bash
tenir runs growth/notes-agent
```

## `tenir status`

Show the platform, or one workload's card, state, runs and decisions, through the keeper.

```text
tenir status [OPTIONS] [WORKLOAD]
```

Without a workload, it shows the platform as the keeper last saw it: its last tick, to the second, how many decisions, approvals and unmet workloads are open beside it, each component with its version and why it is there, what the charter's pins hold back, the open decisions, Tenir's pull requests that a person closed, and every workload's state. For a closed pull request it says how to let Tenir go on: reopen it. If its branch was deleted, GitHub's "Restore branch" on the pull request comes first. If the record holds the decline, its changelog entry goes from `main` first, in a pull request. Each option of an open decision has under it the `tenir decide` command that takes it, and an answer that waits in an open pull request is named. The keeper's line says `idle` only when nothing is open. While the platform is built, the first line names the step it is at, and when something of that step waits, the second names the one thing that explains it best, such as a volume claim, a pod that fits on no node, an image that cannot be pulled or a container that keeps crashing. It quotes the cluster's reason, without secrets and cut to a readable length, and says what to do and whether waiting may cure it. When the cluster gives no reason, it says what still waits and nothing more. When the keeper has nothing else to do than a pull request that a person closed, its line says that it waits on a person, and a workload whose placement was closed names that pull request. When a door install that is already open, and that `main` moved past, waits until the keeper can read which issuer the cluster's API server names for service account tokens, its line reads `waiting on #<n>, <title>: <why>`, with the time left. The keeper waits for that read for an hour at most, and then catches the change up like any pull request the record no longer leads to. When no verdict of the gate is coming for an open pull request, or its run has been queued for more than five minutes, a line of its own says why, in GitHub's words where it gave some, what to do, and when Tenir asks the gate again: see [Workflow minutes, and a gate that says nothing](../guides/gate-setup.md#workflow-minutes-and-a-gate-that-says-nothing). `--json` has those words as `gateRun` of the pull request, in `changes`. While GitHub says that the rate limit of Tenir's app is reached, it also says until when the keeper's requests to GitHub wait: GitHub names the time, and the keeper goes on then. With a workload, it shows that workload's card, its state and why, its recent runs and its open decisions. A workload that has not run on its own yet has its latest proof named among its recent runs.

| Argument or flag | Meaning |
| --- | --- |
| `[WORKLOAD]` | The workload, as `<team>/<name>`. Without it, the platform. |
| `--cluster`, `--keeper` | See [Through the keeper](#through-the-keeper). |
| `--json` | Print the keeper's answer as JSON. |

```bash
tenir status growth/notes-agent
```

## `tenir verify`

Check a change to a record repository against its charter.

```text
tenir verify [OPTIONS] --base <BASE> --head <HEAD> --actor <ACTOR>
```

This is the gate. It lists every change between the two revisions, judges each one against the charter of the base revision, and says which are allowed, which need an approval and from whom, and which are refused. It exits with status 0 when every change is allowed, 1 when one is not, and 66 when the revisions cannot be read. The record's workflow `tenir-verify.yml` runs it on every pull request and posts the result as the check `tenir/verify`; see [Setting up the gate](../guides/gate-setup.md).

The change is judged by everyone who pushed to it, not only by who opened it. Being the author meets a crew's need only when the actor and everyone who pushed are in that crew. When who pushed is not known, being the author meets no need, and the change waits for an approval. When the charter's `bot` opened the change or pushed to it, the change is judged as Tenir's. When someone else opened it or pushed to it too, or who pushed is not known, it has to pass as theirs as well: a workload's change needs its team, and what only Tenir writes needs ops. An approval counts as before: from a member of the crew who is neither the actor nor the bot. The report names who pushed when someone other than the actor did, or says it is not known.

The workflow reads who pushed from the repository's activity on the pull request's branch, since the branch was last created before the pull request was opened, with who merged another pull request into it, and passes each login with `--pushed-by`. For a pull request from a fork, whose pushes are not in that activity, and when the activity does not reach the branch's creation, does not have the head's own push or names an account GitHub no longer has, it passes `--pushers-unknown`.

| Flag | Meaning |
| --- | --- |
| `--dir <FOLDER>` | The folder that holds the record. Default: `.`. |
| `--base <BASE>` | The revision the change merges into. Its charter decides. |
| `--head <HEAD>` | The revision with the change. |
| `--actor <ACTOR>` | The login of the change's author: who opened the pull request. |
| `--pushed-by <LOGIN>` | A login that pushed to the change. Repeat it for everyone who did. Without it, and without `--pushers-unknown`, the actor alone pushed. |
| `--pushers-unknown` | Who pushed to the change is not known, as for a pull request from a fork. It cannot go with `--pushed-by`. |
| `--base-branch <BASE_BRANCH>` | The branch the pull request merges into, as the Git host names it. With `--default-branch`, a change to any other branch fails: a verdict belongs to the default branch, and a pass against a side branch must not count once the pull request points at it. |
| `--default-branch <DEFAULT_BRANCH>` | The record repository's default branch. |
| `--approved-by <LOGIN>` | A login that approved the change. Repeat it for every approval. |
| `--json` | Print the report as JSON. |
| `--offline` | Do not read the registry, where a newly materialised workload's wrapped image is checked. |
| `--images-by-keeper` | Leave the images to the keeper, as the record's workflow does: read no registry, and say in the report that the keeper judges the images before Argo CD applies them. Not with `--offline`. |

```console
$ tenir verify --base main --head HEAD --actor avery --offline
tenir verify: passed
author: avery; approvals: none

changes:
  allowed  readme changed: the README is free text
```

## `tenir agent`

Answer what people ask Tenir in Slack and in the console, with a model, inside the cluster.

```text
tenir agent [OPTIONS]
```

This is the mode the agent's Deployment runs, which the `tenir` pack renders once the charter names a Slack channel or a console; people do not run it by hand. It answers only the Slack process and the console, on `--listen`, and only a request with the token in `--door-file` or in `--console-door-file`. To answer, it asks the keeper's read-only questions on the keeper's engine port, with the token in `--token-file`, and what it reads passes Tenir's secret filter before the model sees it. It changes nothing: a run or a change someone asks for goes back to the Slack process or the console, which asks the keeper.

| Flag | Meaning |
| --- | --- |
| `--listen <LISTEN>` | Where the agent listens, for the Slack process and the console. Env: `TENIR_AGENT_LISTEN`. Default: `0.0.0.0:8090`. |
| `--keeper <KEEPER>` | The keeper's engine port, where its read-only questions are. Env: `TENIR_KEEPER`. Default: `http://tenir-keeper:8081`. |
| `--token-file <TOKEN_FILE>` | The agent's own token for the keeper, from a mounted Secret. Env: `TENIR_AGENT_TOKEN_FILE`. Default: `/var/run/secrets/tenir/agent/token`. |
| `--door-file <DOOR_FILE>` | The token the Slack process presents, from a mounted Secret. Without it, every question from Slack is refused. Env: `TENIR_AGENT_DOOR_FILE`. Default: `/var/run/secrets/tenir/agent-door/token`. |
| `--console-door-file <CONSOLE_DOOR_FILE>` | The token the console presents, from a mounted Secret. Without it, every question from the console is refused. The agent starts with either token, and refuses to start with neither. Env: `TENIR_AGENT_CONSOLE_DOOR_FILE`. Default: `/var/run/secrets/tenir/console-agent/token`. |
| `--key <KEY>` | The model key. Without it, the agent answers every question that no model is set up for this cluster, and the console and Slack say so. Env: `TENIR_ENGINE_KEY`. |
| `--url <URL>` | The model's endpoint. For Anthropic, empty means Anthropic's own. Env: `TENIR_ENGINE_URL`. |
| `--model <MODEL>` | The model. Env: `TENIR_ENGINE_MODEL`. Default: `claude-haiku-5-5`. |
| `--provider <PROVIDER>` | `anthropic`, or `openai` for any endpoint that speaks OpenAI's API. Env: `TENIR_ENGINE_PROVIDER`. Default: `anthropic`. |
| `--turns <TURNS>` | The most turns of the model for one answer. The last offers no tool, so that the model answers from what it read. Default: `12`. |
| `--tokens <TOKENS>` | The most tokens the model writes in one turn. Default: `4000`. |
| `--seconds <SECONDS>` | The most seconds one answer takes. Default: `180`. |

The pack's Deployment takes the key, the model and the provider from the Secret `tenir-agent-model`, which [Tenir in Slack](../guides/slack.md) makes.

## `tenir slack`

Run Tenir's Slack process, inside the cluster; or print the manifest to create Tenir's Slack app from.

```text
tenir slack [OPTIONS]
tenir slack manifest
```

`tenir slack manifest` prints the manifest that a team creates its own Slack app from, as [Tenir in Slack](../guides/slack.md) shows. Without a command, it is the mode the Slack process's Deployment runs; people do not run it by hand. It opens a socket to Slack from inside the cluster, keeps one message for each of the keeper's matters in the channels the charter names, answers a mention through the agent, and asks the keeper for a run or a change that someone asks for. A ledger of what it posted lets a matter's message change in place after the process restarts.

| Flag | Meaning |
| --- | --- |
| `--keeper <KEEPER>` | The keeper, inside the cluster. Env: `TENIR_KEEPER`. Default: `http://tenir-keeper:8080`. |
| `--agent <AGENT>` | The agent that answers with a model. Without it, a mention gets the plain status. Env: `TENIR_AGENT`. |
| `--tokens <TOKENS>` | The directory of the mounted Secret that holds `bot-token` and `app-token`, and optionally `keeper-token` and `agent-token`. Each is also read from `TENIR_SLACK_BOT_TOKEN`, `TENIR_SLACK_APP_TOKEN`, `TENIR_SLACK_KEEPER_TOKEN` and `TENIR_AGENT_TOKEN` when those are set. Env: `TENIR_SLACK_TOKENS`. Default: `/var/run/secrets/tenir/slack`. |
| `--ledger <LEDGER>` | Where the ledger of posted messages is kept. Env: `TENIR_SLACK_LEDGER`. Default: `/var/lib/tenir/slack/ledger.json`. |
| `--every <EVERY>` | How often the channels are brought in step with the keeper, in seconds. Env: `TENIR_SLACK_SECONDS`. Default: `10`. |
| `--github-client-id <GITHUB_CLIENT_ID>` | The client ID of the team's own `tenir` GitHub App, for people who act from Slack in their own name where the charter allows it. Without it, nobody acts from Slack. Env: `TENIR_GITHUB_CLIENT_ID`. |
| `--record <URL>` | The record repository's address, such as `https://github.com/acme/record`. Env: `TENIR_REPOSITORY`. |
| `--github <GITHUB>` | GitHub, where people sign in. Default: `https://github.com`. |
| `--github-api <GITHUB_API>` | GitHub's API, where people act. Default: `https://api.github.com`. |

## `tenir console`

Run Tenir's console, inside the cluster: the pages where whoever can read the record signs in with GitHub and sees what Tenir keeps.

```text
tenir console [OPTIONS] --address <ADDRESS> --cluster <CLUSTER> --record <URL> --github-client-id <GITHUB_CLIENT_ID>
```

This is the mode the console's Deployment runs, which the `tenir` pack renders once the charter has a `console` entry; people do not run it by hand. It serves its pages on `--listen`, which ops reach through their own ingress or a port-forward. People sign in through the team's own `tenir` GitHub App, and only a person who can read the record repository gets a session, which lasts eight hours or until the console restarts. The console reads the keeper when a page is opened and keeps no copy of what it shows. It keeps a person's GitHub sign-in only while the charter's `actForPeople` is on, as the pack passed it and as the keeper reads the charter.

| Flag | Meaning |
| --- | --- |
| `--listen <LISTEN>` | Where the console listens, for ops' ingress or a port-forward. Env: `TENIR_CONSOLE_LISTEN`. Default: `0.0.0.0:8070`. |
| `--address <ADDRESS>` | Where people open the console, as the charter's console entry names it: GitHub sends them back to its `/github/callback`. Env: `TENIR_CONSOLE_ADDRESS`. |
| `--act-for-people <ACT_FOR_PEOPLE>` | Whether people may act in their own name, as the charter's console entry says. The keeper's reading of the charter must say so too. Env: `TENIR_CONSOLE_ACT_FOR_PEOPLE`. Default: `false`. |
| `--cluster <CLUSTER>` | The cluster's name, as the record names it. Env: `TENIR_CLUSTER`. |
| `--record <URL>` | The record repository's address, such as `https://github.com/acme/record`. Only a person who can read it gets a session. Env: `TENIR_REPOSITORY`. |
| `--keeper <KEEPER>` | The keeper, inside the cluster. Env: `TENIR_KEEPER`. Default: `http://tenir-keeper:8080`. |
| `--agent <AGENT>` | The agent that answers questions with a model. Without it, the ask box says that no model is set up. Env: `TENIR_AGENT`. |
| `--tokens <TOKENS>` | The directory of the mounted Secrets: `client-secret`, the `tenir` app's client secret, and `keeper-token` and `agent-token`, by which the keeper and the agent know the console. Each is also read from `TENIR_CONSOLE_CLIENT_SECRET`, `TENIR_CONSOLE_KEEPER_TOKEN` and `TENIR_CONSOLE_AGENT_TOKEN` when those are set. Env: `TENIR_CONSOLE_TOKENS`. Default: `/var/run/secrets/tenir/console`. |
| `--github-client-id <GITHUB_CLIENT_ID>` | The client ID of the team's own `tenir` GitHub App, which signs people in. Env: `TENIR_GITHUB_CLIENT_ID`. |
| `--github <GITHUB>` | GitHub, where people sign in. Env: `TENIR_GITHUB`. Default: `https://github.com`. |
| `--github-api <GITHUB_API>` | GitHub's API. Env: `TENIR_GITHUB_API`. Default: `https://api.github.com`. |

## `tenir wrap`

Append the runner layer to an owner's image and push the result.

```text
tenir wrap [OPTIONS] --runner <RUNNER> --to <TO> <IMAGE>
```

AX runs a task only from an image that holds its runner. `tenir wrap` appends the AX pack's runner layer to the owner's image, without a build, and pushes the result to the charter's registry. The keeper runs it as a Job that holds the push credential; you can run it by hand to see what the keeper would make.

| Argument or flag | Meaning |
| --- | --- |
| `<IMAGE>` | The owner's image, such as `ghcr.io/acme/agent:1.4`. |
| `--runner <RUNNER>` | The runner layer's artifact: the AX pack's `runnerLayer` image, or its copy in the charter's registry. |
| `--to <TO>` | The charter's registry path to push to, such as `ghcr.io/acme/tenir`. |
| `--arch <ARCH>` | The cluster's node architecture, such as `arm64`. Without it, this machine's. |
| `--registry-config <FILE>` | A Docker configuration file whose `auths` hold the registries' credentials. Without it, `$DOCKER_CONFIG/config.json` or `~/.docker/config.json`. Read as a file alone: an entry left to a credential helper is refused. |
| `--endpoint <REGISTRY=URL>` | Reach a registry elsewhere than at its name, as the nodes' containerd does, such as `localhost:5001=http://kind-registry:5000` in kind. |
| `--json` | Print the result as JSON. |

The runner layer's reference is the `runnerLayer` entry under `images` in `packs/ax/pack.yaml` of the release you run.

```bash
tenir wrap ghcr.io/acme/notes-agent:1.0 --runner "$RUNNER_LAYER" --to ghcr.io/acme/tenir --arch arm64
```

## `tenir check-wrap`

Check that a wrapped image is its original plus exactly the runner layer.

```text
tenir check-wrap [OPTIONS] --original <ORIGINAL> --runner <RUNNER> <WRAPPED>
```

It reads only manifests and configs, and exits with status 1 when the wrapped image is anything other than the original with the runner layer on top, and with 66 when it cannot read one of them. The keeper makes the same check when a workload is placed, and so does `tenir verify` run by hand.

| Argument or flag | Meaning |
| --- | --- |
| `<WRAPPED>` | The wrapped image. |
| `--original <ORIGINAL>` | The owner's image it was made from. |
| `--runner <RUNNER>` | The runner layer's artifact it was made with. |
| `--arch <ARCH>` | The cluster's node architecture, such as `arm64`. Without it, this machine's. |
| `--registry-config <FILE>` | A Docker configuration file whose `auths` hold the registries' credentials. Without it, `$DOCKER_CONFIG/config.json` or `~/.docker/config.json`. Read as a file alone: an entry left to a credential helper is refused. |
| `--endpoint <REGISTRY=URL>` | Reach a registry elsewhere than at its name, such as `localhost:5001=http://kind-registry:5000` in kind. |
| `--json` | Print the result as JSON. |

```bash
tenir check-wrap ghcr.io/acme/tenir/notes-agent@sha256:<digest> \
  --original ghcr.io/acme/notes-agent:1.0 --runner "$RUNNER_LAYER" --arch arm64
```

## `tenir stage`

Copy an agent's image into the charter's registry by its digest, as it is.

```text
tenir stage [OPTIONS] --to <TO> <IMAGE>
```

Agent Substrate runs an agent's image as it is, so Tenir never wraps it: it copies it, by its digest, into the registry the cluster's nodes pull from, and the draft names that copy. It reads the image for the cluster's node architecture, copies its manifest and layers to `<TO>/<the image's last name>` under the same digest, beside a tag made of `stage-` and the first 16 hexadecimal characters of that digest, such as `stage-3f9a1c0e7b2d4a65`, and prints what it read of the image: its command, the ports it exposes, its volumes and its health check's path, which it reads only from an HTTP address on the image's own machine, such as `http://localhost/healthz`. Only the image for that one architecture is copied, not an index of several: nodes of another architecture cannot run the copy. The config it reads is at most 4 MiB, and what it prints of an agent's image is bounded: at most 64 volumes, 64 ports, 128 labels, 128 variable names and 64 arguments, each value at most 1024 characters, with a sentence for each bound that cut. A second run copies nothing. The keeper runs it as a Job that holds the push credential, when a team declares an agent.

| Argument or flag | Meaning |
| --- | --- |
| `<IMAGE>` | The owner's image, such as `ghcr.io/acme/release-helper:1.4`. |
| `--to <TO>` | The charter's registry path to copy to, such as `ghcr.io/acme/tenir`. |
| `--arch <ARCH>` | The cluster's node architecture, such as `arm64`. Without it, this machine's. |
| `--registry-config <FILE>` | A Docker configuration file whose `auths` hold the registries' credentials. Without it, `$DOCKER_CONFIG/config.json` or `~/.docker/config.json`. Read as a file alone: an entry left to a credential helper is refused. |
| `--endpoint <REGISTRY=URL>` | Reach a registry elsewhere than at its name, such as `localhost:5001=http://kind-registry:5000` in kind. |
| `--json` | Print the result as JSON. |

```bash
tenir stage ghcr.io/acme/release-helper:1.4 --to ghcr.io/acme/tenir --arch arm64
```

## `tenir copy-images`

Copy every image this release runs into the charter's registry, by digest.

```text
tenir copy-images [OPTIONS] --to <TO>
```

When the charter names a registry, the cluster pulls every image the platform runs from there, under the same digest, so the registry must hold them before the build reaches them. `tenir copy-images` copies them: each image the packs pin, then Tenir's own image last. It leaves out those that only models need, unless `--charter` names a charter that allows models. Each goes to `<TO>/<the image's last name>@<digest>`, which is where the generated tree pulls it from. A keeper finds a new release by the tag of Tenir's own image, so it sees the release only once the other images are in; before it moves a component, it also checks that the registry holds every image its plan pins.

An index goes whole, with every manifest it lists, so that it keeps its digest. Each manifest's digest is checked as it is read, and each blob's as it streams; the blobs go first, a few at once, then each manifest, then the index. An image that is there already is left alone, so a second run copies nothing. An index that lists another index is refused. Tenir's own image is named by its release's tag: its digest is read once, the image is copied under it, and the last line names it for `tenir install --image`. It also goes under that tag, even when it was there already, since the keeper looks for newer releases among the version tags of the repository its own image comes from, and a repository that holds an image by digest alone has no tags to list.

The credentials are those that `--registry-config` holds, or `$DOCKER_CONFIG/config.json`, or `~/.docker/config.json`, for each registry, read as a file alone: an entry that the file leaves to a credential helper, through `credsStore` or `credHelpers`, is refused, and no helper and no keychain is ever asked. Give a file whose `auths` hold the credentials themselves, such as `{"auths": {"ghcr.io": {"auth": "<base64 of user:token>"}}}`. When a registry refuses an image for want of them, the last lines name the registry whose entry the file lacks. A read that a registry throttles, as ECR Public and Docker Hub do to anonymous clients, is made again after a wait of 1, 2, 4 and then 8 seconds. It exits with status 1 when any image could not be copied, after trying the others.

Where the registries that hold the images cannot be reached, as from a machine that cannot reach `ghcr.io`, `--from-layouts` reads them from OCI image layouts on disk instead: a folder that is a layout, an `index.json` beside its blobs, or that holds layouts in the folders directly inside it, one image each or several. An image is found by the digest it is pinned to, or, for Tenir's own image, named by its release's tag, by its reference annotation (`io.containerd.image.name`, or a whole reference in `org.opencontainers.image.ref.name`) or by the `REFERENCE` file beside the layout's `index.json`. The same digests are pushed, each manifest and blob checked against its digest as it is read, so a blob that is not its digest is refused before the registry commits it. An image the layouts do not hold is read from its registry. The release's image export holds Tenir's image and every image the packs pin but the model server, which is public and is read from its registry, and [Releasing](../contributing/releasing.md#tenirs-images-as-files) says how to get it. When Tenir's own images are refused without `--from-layouts`, the last line says so.

| Flag | Meaning |
| --- | --- |
| `--to <TO>` | The charter's registry path, such as `localhost:5001/acme`. |
| `--image-repository <REPOSITORY>` | The repository Tenir's own image is copied from, under this release's tag, so that a build of Tenir published before its release can be run. Also read from `TENIR_IMAGE_REPOSITORY`, the variable the gate's workflow reads for the same. Default: `ghcr.io/tenir-dev/tenir`. |
| `--charter <FILE>` | The record's charter, such as `charter/lab.yaml`. When it allows models, the images that only models need are copied too. One of them alone, the model server, is larger than all the others together. This release serves no model yet, so it copies the same images with a charter and without. |
| `--list` | Print each image and where it goes, `from to` on each line, and copy nothing. |
| `--jobs <JOBS>` | Blobs copied at once. Default: 4. |
| `--registry-config <FILE>` | A Docker configuration file whose `auths` hold the registries' credentials. Without it, `$DOCKER_CONFIG/config.json` or `~/.docker/config.json`. Read as a file alone: an entry left to a credential helper is refused. |
| `--from-layouts <DIR>` | A folder of OCI image layouts to read the images from instead of their registries, such as the release's image export. An image the layouts do not hold is read from its registry. |
| `--endpoint <REGISTRY=URL>` | Reach a registry elsewhere than at its name, such as `localhost:5001=http://kind-registry:5000` from inside kind. |
| `--json` | Print the result as JSON. |

```bash
tenir copy-images --to localhost:5001/acme
tenir copy-images --to registry.example.com/acme --registry-config push.json --from-layouts tenir-images
```

## `tenir help`

Print this message or the help of the given subcommand(s).

```text
tenir help [COMMAND]...
```

`tenir help <command>` prints the same as `tenir <command> --help`. For the commands under Every day and Ops, and for `onboard`, `preflight`, `login` and `install`, that help ends with an example. Every command also takes `-h` for a shorter summary.

```bash
tenir help install
```

## Commands Tenir runs itself

Thirteen more commands are hidden from `tenir --help`. Tenir's own Jobs and pods run them; people do not.

| Command | What runs it | What it does |
| --- | --- | --- |
| `tenir ensure-secret --namespace <NAMESPACE> --name <NAME> --key <KEY>` | A pack's Job, such as the AX pack's password Job | Creates a Secret with a random value under `<KEY>` when it is missing. |
| `tenir sample-image --to <TO> --arch <ARCH> --registry-config <FILE> [OPTIONS]` | The Job that onboarding starts on the cluster | Makes Tenir's sample agent, `echo`, and pushes it to the registry with the Docker configuration it is given. |
| `tenir held-images --registry-config <FILE> [OPTIONS] [IMAGES]...` | The Job that onboarding starts on the cluster to check a mirror with the read Secret, or else the push Secret | Says whether the registry holds the images it is given, each pinned by digest, reading with the Docker configuration it is given. |
| `tenir run-driver --workload <WORKLOAD> --deadline <DEADLINE> [OPTIONS]` | A workload's run Job | Runs the workload's task once through AX, reads the runner's exit record from the task's log, writes the result onto the Job and deletes the task. |
| `tenir session-driver --team <TEAM> [OPTIONS]` | The pods of a team's session driver | Creates the templates and sessions of the team's agents in Agent Substrate, and answers the door about each request for one of them. |
| `tenir key-relay --issuer <ISSUER> [OPTIONS]` | The door's pods, beside Envoy | Serves the API server's signing keys to the door's Envoy on the pod's loopback address, and nothing else. |
| `tenir agent-trial --url <URL> --ready <PATH> [OPTIONS]` | A declared agent's trial Job, in the team's runs namespace | Calls the draft version's ready path once through the door's candidate route with the pod's token, again while the router says the session is still resuming or the door or the session driver answers in the agent's stead, ends the session, and prints what it saw as one line for the keeper: each answer's status, times, class and a short excerpt. |
| `tenir agent-proof --url <URL> --plan <PLAN> [OPTIONS]` | A placed agent's proof Job, in the team's runs namespace | Proves the agent's version with its scenarios through the door's candidate route, as the team's scenario account with the pod's token, each run in a session of its own, and prints what it saw as one line for the keeper. |
| `tenir model-fetch --source <SOURCE> --into <FOLDER> --keep <FOLDER>... [OPTIONS]` | A model's fetch Job, in the namespace of the team's models | Fetches a model's files from Hugging Face into its volume, after it removed those of versions that are gone, and goes on where an earlier try stopped. It checks each file against the size and the hash that Hugging Face lists, and logs how far it is. When it fails, its last line says why and its exit status whether a new try can work. The keeper starts it for a placed model. Models are not ready in this release, so it starts none yet. |
| `tenir model-proof --version <VERSION> --plan <PLAN> [OPTIONS]` | A model's proof Job, in the namespace of the team's models | Tells the load generator beside it what to send to the version `<team>/<model>@<id>`, stage by stage, reads its reports, and stops after the first stage in which a class misses its promise. Its last line says what it measured, or why it says nothing of the model. The keeper starts it, once the version's server is ready. |
| `tenir service-proof --url <URL> --plan <FILE> --rounds <ROUNDS> [--cadence]` | The Jobs that check a service, in the namespace of the team's services | Sends the requests of the service's scenarios to one version of it, round after round, each once and on a new connection, and judges each answer by its status, its body and its time, up to its last byte. With `--cadence` it leaves out the scenarios that say `during: proof`. Its last line says for each scenario which rounds passed, how long the longest answer took and why a round failed, and never holds an answer's body. It exits with 0 when every scenario passed as often as the pass rule asks, 1 when one did not, and 2 when it could not try, which says nothing of the service. Services are not ready in this release, so nothing starts it yet. |
| `tenir restart-deployment --namespace <NAMESPACE> --name <NAME> --reason <REASON>` | The Job that follows a change of the credential provider's policy | Restarts a Deployment, stamping the reason on its pod template. |
| `tenir engine-job --keeper <KEEPER> --job <JOB> --token <TOKEN> --key <KEY> --url <URL> --model <MODEL> [OPTIONS]` | A pod the keeper starts | Runs one engine job against the model, through OpenAI's API or Anthropic's, and hands its answer back to the keeper. |

Their flags are in `tenir <command> --help`.
