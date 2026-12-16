# Security model

This page says what Tenir trusts, which identity may do what, what the gate enforces, how secrets and network reach are handled, and, plainly, what Tenir does not protect against today. It is for operators deciding whether to let Tenir into a cluster, and for anyone reviewing its security. The words it uses are defined in [concepts](concepts.md), and the parts in [architecture](architecture.md). To report a vulnerability, follow [SECURITY.md](../SECURITY.md).

## The idea

Tenir acts on clusters that teams depend on, and part of it calls a language model that reads text an attacker can write. So Tenir is built to keep the charter's limits even when the keeper, or the model, is wrong or taken over:

- **Code decides; the model only drafts.** Every action is taken by deterministic code. A model's output is a typed proposal that the same code validates, and Tenir works without a model at all.
- **The keeper holds no cluster-wide write.** It writes only in `tenir-system` and creates run Jobs in the teams' runs namespaces. Everything else reaches the cluster as a merged commit that the GitOps engine applies.
- **The gate sits outside the keeper.** Every change Tenir makes is a pull request. A required check, `tenir verify`, judges it in the record repository's CI, against the charter on the default branch, and posts its result under an identity the keeper does not hold.
- **Kubernetes holds the rest.** Roles, Pod Security levels, quotas, network policies and Agent Substrate's egress gateway carry the limits, so they hold whatever Tenir's code does.

Each of these has limits. The [last section](#what-tenir-does-not-protect-against) lists every one known today.

## Trust boundaries

| Boundary | What crosses it | What guards it |
| --- | --- | --- |
| People and GitHub | Pull requests, approvals and merges | GitHub's sign-in. Tenir knows people only by their GitHub login, and the charter says who is ops and who is on each team. |
| GitHub and the cluster | What merges to the record's default branch | The gate, enforced by the keeper on every account, and by a GitHub ruleset where the plan allows one. Argo CD applies only the default branch, up to the last commit that passed. |
| The gate and the keeper | The `tenir/verify` check | Two GitHub Apps. The keeper holds Tenir's app, never the gate's, and counts a check only from the gate's app. |
| The keeper and the rest of the cluster | Kubernetes API calls | The keeper's service account and its roles. |
| The sandbox and everything else | The agent's processes and its network traffic | gVisor, and Agent Substrate's egress gateway. |
| The engine and everything else | Evidence in, a typed document out | An engine pod has no Kubernetes rights, sees only filtered text, and reaches only the keeper and HTTPS on public addresses. |
| Slack and the cluster | Mentions and clicks in; messages and answers out | The charter's list of channels, and a Slack process with no Kubernetes rights that reaches only the keeper, the agent and HTTPS outside. What it asks the keeper to change is a pull request that the gate judges. |
| A browser and the console | Pages and a session's cookie to the browser; questions, forms and GitHub's sign-in to the console | "Sign in with GitHub" through the team's own `tenir` app, which gives a session only to someone who can read the record repository; a token of its session on every form, and a cookie sent only with the console's own requests; and a console with no Kubernetes rights that reaches only the keeper, the agent and HTTPS outside. What it asks the keeper to change is a pull request that the gate judges. |
| The agent and everything else | A thread and what it read in, an answer out | An agent pod has no Kubernetes rights, reads only the keeper's read-only endpoints, behind its own token and the secret filter, and changes nothing. |
| The cluster and the outside | Model calls, registry pulls and pushes, the hosts in each workload's reach, webhooks | Network policies, the egress gateway, and credentials that live only in Secrets. |

## Identities

| Identity | Held by | What it may do |
| --- | --- | --- |
| **A person** | Their GitHub account. The CLI signs them in with `tenir login`, through the `tenir` GitHub App's device flow, and keeps the sign-in on their machine, readable by them alone. | Open pull requests, approve and merge, in their own name only. The CLI asks the charter first and refuses an action their crew may not take; the gate judges whatever is opened. |
| **The `tenir` GitHub App** (Tenir's identity, the charter's `bot`) | The keeper, through its private key in the Secret `tenir-github-app`, which only the keeper's pod mounts | On the record repository only: read and write contents and pull requests, read checks, read and write Actions (to ask the gate to run again). It has no permission on workflow files, so it cannot change the gate's workflow. Its client secret, in the Secret `tenir-console`, which only the console mounts, lets the console sign people in through the app, and gives the console none of the app's own permissions. |
| **The `tenir-verify` GitHub App** (the gate) | A secret of the GitHub environment `tenir-verify`, which only a workflow run from the default branch may use. It never enters the cluster. | Post check runs. Read pull requests and contents. |
| **The team's Slack app** | The Slack process, through its bot token and app-level token in the Secret `tenir-slack` | Be told when someone mentions it or clicks its buttons, read the thread it was mentioned in, and post and change its own messages in the channels it was added to. It is sent only the messages that mention it. |
| **A person signed in from Slack** | The Slack process's memory, until it restarts. The person connects GitHub once from Slack, through the `tenir` GitHub App's device flow. | What the CLI may do in their name, where the charter's `actForPeople` lets Slack act for people. The charter is asked first, and the gate judges the pull request. |
| **A person signed in to the console** | A session in the console's memory, which an `HttpOnly` cookie names, for eight hours or until the console restarts. They sign in with GitHub through the `tenir` GitHub App. The console keeps their GitHub token only where the charter's `console.actForPeople` lets it act in their name, and for as long as the session. | Look, ask and ask for things in the console, by what the charter says of their login. With `actForPeople`, what the CLI may do in their name: the charter is asked first, and the gate judges the pull request. |
| **The gate workflow's token** | GitHub Actions | Read contents, pull requests and packages. [Setting up the gate](guides/gate-setup.md) also makes every workflow's token read-only and keeps workflows from approving pull requests. |
| **`tenir-keeper`** | The keeper's pod | See [the keeper's account](#the-keepers-account) below. |
| **`tenir-trial`** | Trial runs in `tenir-system` | `get` and `patch` on Jobs in `tenir-system`; `list` and `get` on pods, and `get` on `pods/log`, in the worker pool's namespace. |
| **`tenir-engine`** | Engine pods | Nothing: the account mounts no token. |
| **`tenir-slack`**, **`tenir-agent`**, **`tenir-console`** | The Slack process, the agent and the console | Nothing: the accounts mount no token. |
| **`tenir-chat-tokens`** | The Job that makes the tokens the Slack process, the console, the agent and the keeper know each other by | `create` on Secrets, and `get` on the ones it makes, in `tenir-system`. |
| **The wrap Job** | Its pod in `tenir-system` | No service account token. It mounts the registry push credential. |
| **`tenir-run-driver`** | One per team, in `tenir-runs-<team>` | `get` and `patch` on Jobs in its runs namespace; `list` and `get` on pods, and `get` on `pods/log`, in the worker pool's namespace. |
| **`door`** | The door's pods, in `tenir-door`. Only the key relay mounts its token; Envoy mounts none | No role of its own. The key relay reads the API server's signing keys with the account's token, as any account may. Its pod certificate, `spiffe://cluster.local/ns/tenir-door/sa/door`, is the door's identity towards Agent Substrate's router and the session drivers. |
| **`session-driver`** | One per team that has an agent, in `tenir-runs-<team>` | In Kubernetes: `list` on ConfigMaps, `create` on Leases, `get` and `update` on the Lease `tenir-session-driver`, and `create` and `patch` on events, all in its runs namespace; no Secret, no pod. In Agent Substrate: `editor` of the team's atespace, through the access policy that Agent Substrate's access Job writes, so it makes the team's actor templates and actors and nobody else's. Its token for Agent Substrate's API is for the audience `api.<Agent Substrate's namespace>.svc`, `api.ate-system.svc` by default. |
| **`tenir-scenario`** | One per team that has an agent, in `tenir-runs-<team>` | Nothing in Kubernetes. Tenir runs no Job as it yet. The session driver admits it on the candidate route of the team's agents and on no other route. |
| **`ax-server`** | AX's server | `get`, `list` and `watch` on Secrets in `ax-system` and in each team's runs namespace. A global owner of Agent Substrate. |
| **`agent-substrate-installer`** | Agent Substrate's install, upgrade, uninstall and access-policy Jobs, in `tenir-install` | `cluster-admin`, through the ClusterRoleBinding `tenir-agent-substrate-installer`. |
| **Argo CD** | Its own accounts, in `argocd` | Applies the record through two projects. `tenir-system` takes `platform/<cluster>/system/` and may create any kind, cluster-wide kinds included, in any namespace. `tenir-apps` takes `apps/` and may create only ConfigMaps and CronJobs, only in `tenir-runs-*`, and no cluster-wide kind. |

Two small accounts do one thing each: `tenir-credential-restart` may `get` and `patch` the credential provider's Deployment and nothing else, and `ax-postgres-password` may create AX's database password when it is missing and read it.

### The keeper's account

The keeper runs as the service account `tenir-keeper` in `tenir-system`. It has exactly these rights.

| Role | Where | Rights |
| --- | --- | --- |
| ClusterRole `tenir-reader` | The whole cluster | `get`, `list` and `watch` on the core group's configmaps, endpoints, events, limitranges, namespaces, nodes, persistentvolumeclaims, persistentvolumes, pods, replicationcontrollers, resourcequotas, serviceaccounts and services: not Secrets. The same on every resource of the groups `admissionregistration.k8s.io`, `apiextensions.k8s.io`, `apiregistration.k8s.io`, `apps`, `argoproj.io`, `ate.dev`, `autoscaling`, `batch`, `certificates.k8s.io`, `coordination.k8s.io`, `discovery.k8s.io`, `events.k8s.io`, `networking.k8s.io`, `node.k8s.io`, `policy`, `rbac.authorization.k8s.io`, `scheduling.k8s.io` and `storage.k8s.io`. `get` on the API's discovery paths. No write. |
| Role `tenir-keeper` | `tenir-system` | Every verb on Jobs, CronJobs and ConfigMaps. `get`, `list`, `watch` and `delete` on pods, and `get` on `pods/log`. `get` on the Secrets that the charter's `notify` names, by name, and no other Secret. `create` and `patch` on events. Its Lease. |
| Role `tenir-keeper-runs` | Each `tenir-runs-<team>` | `create` on Jobs, and nothing else, to start a run on demand. |
| Role `tenir-keeper-trial` | The `tenir-runs-<team>` of each team with an agent | `create` and `delete` on Jobs, to run a declared agent's trial. Kubernetes checks no account, image, argument or label on a Job's create, so a ValidatingAdmissionPolicy and its binding, `tenir-keeper-trial-<team>`, fail closed and judge every Job the keeper creates or deletes there, in two shapes. **A task's run**, a Job whose pod runs as `tenir-run-driver`, which the keeper starts on demand from a task's CronJob in a team that has tasks too, carries no label of Agent Substrate's and none of the session driver's selector, on the Job or its pod; everything else of it is as Tenir renders it, and its image and command are not pinned, as on a platform without agents. **Every other Job is the trial's own**: the team's trial account `tenir-trial`, no token of its own mounted, Tenir's image in one container told to run `tenir agent-trial` against a candidate route of the team's on the door, with a ready path of no dot segment, query or encoded form, and nothing else (no command, working directory, hook, probe, environment or privilege), run once (`restartPolicy: Never`, `backoffLimit: 0`, parallelism and completions of one, at most 180 seconds, no selector of its own), no node, toleration, priority or runtime class of its own, no host access, nothing mounted but a door token of an hour at most and the door's trust bundle, and only the labels the keeper sets. The keeper may delete only a trial's Job there. This closes, for a team with tasks and agents, what the keeper's right to start task runs left open: a Job as the session driver's account, or with Agent Substrate's access label, in that namespace. The policy is applied in a sync wave before the Role, so the right never comes before its guard, and the keeper reads the policy and its binding before it starts a trial. The trial account holds no right in Kubernetes, and the session driver admits it on the candidate route of a draft version on trial alone, never on a serving agent's route. The guard is a ValidatingAdmissionPolicy of `admissionregistration.k8s.io/v1`, which Kubernetes serves from 1.30; Tenir supports 1.36 and 1.37 for agents. On an older cluster the policy cannot be applied, and the sync of the record's system files stops at it, so neither the right nor what comes after it in that sync is applied, and no trial starts. |
| Role `tenir-keeper-egress-log` | `ate-system` | `list` and `get` on pods, and `get` on `pods/log`, to read which hosts the egress gateway refused. |
| Role `tenir-trial` | `tenir-workers` | `list` and `get` on pods, and `get` on `pods/log`, to read scenario runs' lines. |

Outside Kubernetes roles, the keeper's pod holds Tenir's GitHub App key, carries the label that AX's network policy admits, and, once Agent Substrate's install is done, has a pod certificate that Agent Substrate's router lists, so it can run commands in tasks that have `debug: true`.

`tenir-system` enforces the Pod Security level `restricted`, so the keeper cannot start a pod there that runs privileged or mounts the node.

## What the gate enforces

The gate is `tenir verify`, run by the workflow `.github/workflows/tenir-verify.yml` that `tenir init` writes and ops own. It runs on `pull_request_target`, so it always runs the default branch's copy of the workflow, never one from the pull request. It reads both revisions from Git as data: nothing from the pull request is checked out or run.

### How a pull request is judged

- **Against the default branch.** A pull request into any other branch fails. The gate runs again when a pull request's base changes and when the default branch moves, so a verdict is judged again whenever the branch it was given against moves.
- **With the base's charter.** The charter, the people and the authority table are read from the base revision, never from the change. A pull request cannot authorise itself.
- **By its author, who pushed to it, and its approvals.** The author is the account that opened the pull request. Being the author meets a crew's need only when the author and everyone who pushed to the pull request are in that crew; when who pushed is not known, it meets no need. When Tenir's bot opened the pull request or pushed to it, the change is judged as Tenir's. Only approvals of the head commit count, each reviewer's latest review. An approval by the author, or by Tenir's bot, never counts. When the default branch moves past a pull request of Tenir's, the keeper builds it again on the branch's head, so an approval of the old head never counts for what merges.
- **Change by change.** The gate lists every change in the pull request, gives each its class and undo kind, and judges each one. The pull request passes only when every change is allowed and neither revision has an error.
- **With the release the record follows.** The gate judges with the newest of its workflow's own release and those that `platform/<cluster>/platform.yaml` names at the base and at the head. A pull request can move the gate forward, never back.
- **Closed when in doubt.** A cluster the head cannot be rendered in makes every generated file the change touches a mismatch. The keeper does not apply a commit that places a wrapped image it cannot read in the registry.
- **What a card names, and a merge by hand.** The gate judges files, and a declaration's card is a comment on its pull request, so the gate refuses an agent's image outside the charter's registry but cannot tell one staged image from another. `tenir accept` refuses a head whose image is not the one Tenir's card drafted, when Tenir's latest card on the pull request holds its draft: a declaration with no card, or whose latest card is from before Tenir put its drafts in its cards, has no drafted image to compare, and `tenir accept` checks none there. While the declaration is open the keeper posts a new card for an image changed after the card. A declaration merged without `tenir accept`, by hand or by the Git host's own update and merge, with an image changed after the card, is placed with no card that names that image, provided the gate passes it, which holds the image to the charter's registry. Every image Tenir staged is in that registry, one a trial refused included. What is placed so is tried before it serves, as every first placement of an agent is: until the keeper's trial of it, through the door's candidate route at its accepted size, gets the agent's own 200 on its ready path, its file lists only the team's trial account as its caller, so the session driver refuses every other caller on every route. That covers the image listening on port 80 and answering 200 on its ready path within the wakeup probe's time, and nothing else: not what the image does with a caller's request, the hosts it reaches, nor its start time, which refuses nothing. The gate requires the mark on every first placement, an agent placed over its trial's draft version among them, whatever wrote it, lets it go only alone, and keeps it off an agent that serves; so an older keeper, or a fault of the keeper's, cannot let callers in to an image no trial passed. An agent placed before this was built carries no mark, and is not tried again.

### Who checks the images

The check on GitHub reads the record and no registry. The keeper alone checks the images, inside the cluster, with the read Secret the charter names under `registry`. For each placement that a commit on `main` adds or changes, it checks that the wrapped image is the original plus exactly AX's runner layer, and that the command is the image's own.

- **A wrong image is not applied.** The keeper refuses the commit, whoever brought it and even when `tenir/verify` passed on its pull request, a pull request of Tenir's own included. It opens a decision that names the image and what is wrong with it, and the cluster stays on the last commit that passed.
- **An image the keeper cannot read is not applied either.** The keeper refuses the commit in the same way, and its log and `tenir status` say why. It tries again every five minutes, and applies the commit once the image is read and passes.
- **A credentials file that is there but cannot be used is an error.** The keeper never goes on without credentials because it could not read the file. The error names the file and the registry, and shows no credential.

This holds where the keeper judges `main`. A keeper that does not judge yet, one of 0.7.0 or earlier or one whose Argo CD applications do not keep a pin, checks no image. [Upgrading](guides/upgrading.md#the-gates-workflow) gives the order to move in.

**What GitHub reads.** The workflow on GitHub's runners signs in to a registry for one thing: to pull Tenir's own image. The record's secret `TENIR_REGISTRY_AUTH` is needed only when that image, or the registry of wrapped images, asks for a sign-in that the workflow's own token cannot give. You set it, with read-only credentials: the step `gate` of `tenir onboard` waits for it and prints the `gh secret set` command, and Tenir sends no credential to GitHub itself. The sign-in stays on the runner, outside the container that runs `tenir verify`.

The check passes when every change is allowed. Otherwise it fails with "Not every change is allowed yet", and its report names, change by change, the approvals still needed or the reason for a refusal; a pull request it cannot read fails too. An approval does not start a new run. When a pull request of Tenir's gains one, the keeper asks for a run, once for each head and set of approvals; asking changes nothing that the run judges. Any other pull request is judged again when it moves, when the default branch moves, when someone runs the workflow by hand, as [setting up the gate](guides/gate-setup.md#running-the-gate-again-after-an-approval) shows, or at its next scheduled run, at most six hours later.

### The rules, by what a pull request touches

| What changes | Rule |
| --- | --- |
| A charter | Tenir never changes one. A person's change needs an ops member of the base charter, as author or approver. The first charter is committed before the gate is required. |
| A workload file | Only its team declares, changes or retires it: the author or an approver must be on the team. The file must be complete: an image by digest, an allocation, a finish time, and a pass rule when it has scenarios. The charter must allow tasks in gVisor. While the charter is held, no new workload is accepted. What goes beyond the team's reach or allocation, or a team the charter does not name, is judged by that class's authority as well. A change Tenir makes to a workload's file needs the team as well, except a resize inside the team's allocation, which `workload-same-version` governs. Tenir may retire a draft whose period has ended. |
| A decision | Only Tenir opens one, and only Tenir withdraws one, once, saying why, when its cause has gone; a withdrawn decision is not answered, and an answered one is not withdrawn. Only the crew that owns it answers it, once, and the answer must carry the name of a member of that crew, who must be the author or approve. A decision is never rewritten. It is removed in one case: the crew that owns it takes back an answer of `leave` by removing the decision's file in a pull request, which a member of that crew authors or approves, and Tenir never does; an open decision, an answer other than `leave` and a withdrawn decision stay in the record. |
| The changelog | Only Tenir adds an entry or adds to one. Nothing rewrites an entry. Ops remove one kind, an entry whose outcome is `declined`, to take the decline back, under ops' approval as for answering an ops decision; Tenir removes none, and the gate refuses the removal of every other entry. |
| `platform.yaml` | Only Tenir writes it. Each change in it is judged by its class and undo kind against the authority table: a component installed, moved, swapped or removed; each step that a component new on the platform brings, its install steps up to the one its change opens at, or all of them; each parameter changed, on its own; each step a change opens or moves to; each workload placed. A step whose undo kind is `none` always goes to ops. A change under way names the full commit it began from, which must be the base's commit when it opens and must not change after. A first build, one change for every install step of every component, opens only on a cluster whose base holds nothing but Argo CD and Tenir as `tenir install` applied them, with nothing placed and no change under way, and brings its changelog entry with it; its entry and the commit it began from do not change until it ends. |
| A placement | What `platform.yaml` places must be what was accepted: the same image, schedule, finish time, allocation and reach. Its wrapped image must be, in the registry, the original plus exactly AX's runner layer, and it must run the original image's own command. |
| A generated file | Only Tenir changes one, and only to exactly what its sources render to, with the base's charter. A revert counts only when the cluster's tree equals, byte for byte, the commit its change began from. A generated file the gate cannot check needs ops. |
| A local patch | Always needs ops. |
| The gate's workflow, `CODEOWNERS`, anything else under `.github/` | Tenir never changes them. A person's change needs ops. |
| `README.md` | Free text. |
| A path outside the record | Tenir writes only the record. A person's change passes. |
| Anything, while the charter is held | Every change from Tenir is refused. |

### How authority classes work

Every change Tenir makes falls into one [class](concepts.md#authority), and the charter's `authority` table gives the class `alone`, `ask` or `never`:

- `never`: the gate refuses the change.
- `ask`: the change waits for an approval from the crew that owns it: the workload's team for `workload-same-version`, ops for every other class.
- `alone`: the change passes with no approval, unless its undo kind is `none`, in which case it still goes to ops.

A person's change to a workload always needs the workload's team, and declaring or changing a workload (`workload-new-version`) is always the team's, whatever the charter says. What a workload asks beyond its team's part of the charter is judged by the class it falls into as well: a host or credential the team does not have is `reach`, more than its share is `allocation`, and a team the charter does not name is `team`. A team member's approval meets the team's need; ops' approval meets ops'.

### What GitHub must enforce

The gate binds on every account, because the keeper judges each commit on the default branch itself, as [the next section](#the-gate-without-a-ruleset) says. Where the plan allows it, GitHub enforces the gate as well, and then a failing change never reaches the default branch. [Setting up the gate](guides/gate-setup.md) installs what makes that so:

- a ruleset on the default branch: a pull request is required, `tenir/verify` is required from the `tenir-verify` app only, nobody may bypass, force-push or delete;
- the environment `tenir-verify`, which holds the gate app's key and admits only the default branch;
- workflows with a read-only token that cannot approve pull requests.

On a private repository, rulesets and environments need a paid GitHub plan, and the gate does not need one: no plan and no runner of yours is required. The keeper adds its own guards: the judgement of each commit on the default branch, and two checks: it counts `tenir/verify` only from the app whose ID its Secret names (`verify-app-id`), and it merges only pull requests whose author is the charter's bot. `tenir accept` merges only the declaration's own pull request, and only once that app's check has passed on its head.

## What runs where, and with what rights

| What | Where | Kubernetes rights | Holds | Network |
| --- | --- | --- | --- | --- |
| Keeper | `tenir-system` | [Its account](#the-keepers-account) | Tenir's GitHub App key | Unrestricted egress. Admitted by AX. Listed at Agent Substrate's router. |
| Engine pod | `tenir-system` | None | The model key | The keeper's port 8081, DNS, and port 443 on public addresses, plus any address ranges and ports ops add for a model on a private network |
| Wrap Job | `tenir-system` | None | The registry push credential | Not admitted by AX |
| Slack process | `tenir-system` | None | The Slack app's tokens; the sign-ins of people who act from Slack, in memory | The keeper's port 8080, the agent's port 8090, DNS, and port 443 on public addresses |
| Agent | `tenir-system` | None | The agent's model key | The keeper's port 8081, DNS, and port 443 on public addresses. Only the Slack process and the console reach it. |
| Console | `tenir-system` | None | The `tenir` app's client secret and its tokens for the keeper and the agent; the sessions of the people signed in, and with `actForPeople` their GitHub sign-ins, in memory | Reached on its port 8070 from anywhere, through ops' ingress or a port-forward. It reaches the keeper's port 8080, the agent's port 8090, DNS, and port 443 on public addresses |
| Trial run | `tenir-system` | `tenir-trial` | Nothing | Admitted by AX |
| Run driver | `tenir-runs-<team>` | `tenir-run-driver` | Nothing | Admitted by AX |
| Door | `tenir-door` | `door` ([its account](#identities)) | Its serving certificate and its identity towards the router, mounted into Envoy alone. The key relay holds the account's token and nothing else | Two pods. Envoy, as user 65532, listens on 8443 for callers, which the network policy admits from Agent Substrate's namespace, the runs namespace of each team that has an agent and the namespaces that a placed agent names as callers; on 8090 for its status, admitted from the keeper's namespace alone; and on 8081 for the kubelet's readiness probe. The key relay, as user 10001 on a read-only file system, runs Tenir's image and listens on the pod's loopback address only. Egress is not restricted |
| Session driver | `tenir-runs-<team>`, for a team with an agent | `session-driver` ([its account](#identities)) | Its certificate for the name of its Service, the account's Kubernetes token, its token for Agent Substrate's API, and the agents' files that it lists | Two pods of Tenir's image, as user 10001 on a read-only file system, one leading and one waiting. Port 9001, gRPC over TLS, answers the door's pod certificate alone and is admitted from `tenir-door` alone. Port 8080 is for the kubelet's probes. It reaches the Kubernetes API and Agent Substrate's API. Egress is not restricted |
| The agent | A gVisor sandbox on a worker in `tenir-workers` | None | No credential | HTTPS to the hosts its reach names, through the egress gateway |
| AX | `ax-system` | Secrets of its namespace and the runs namespaces | Its database password | Admits only Tenir's labelled clients |
| Agent Substrate | `ate-system`, and every node | Its own, as upstream sets them | Its certificates | Its router admits only AX's server, the keeper and, once the record has an agent, the door |
| Installer Jobs | `tenir-install` | `cluster-admin` | Nothing of Tenir's | Unrestricted |

The Tenir pack installs the `tenir-keeper` ingress NetworkPolicy during bootstrap and in the GitOps tree. On an existing installation, the new keeper renders it in the `keeper` step after the image step of its self-upgrade. It selects `app.kubernetes.io/name: tenir-keeper` in the pack's namespace. With a CNI that enforces NetworkPolicy, these are the connections ordinary pods can open:

| Source pod (in the keeper's namespace unless noted) | TCP 8080 | TCP 8081 |
| --- | --- | --- |
| `app.kubernetes.io/name: tenir-slack` or `tenir-console`, each only when enabled | Yes | No |
| `app.kubernetes.io/name: tenir-agent` or any pod with the `tenir.dev/engine-job` label | No | Yes |
| Other pods, including matching labels in another namespace | No | No |

This policy sets no egress rules. Kubelet health probes from the keeper's node and a Kubernetes-authorized operator's CLI port-forward still work; neither needs a namespace or CIDR exception. A CNI that ignores NetworkPolicy does not provide this boundary. Ingress policies are additive: another policy selecting the keeper can widen access. In particular, allowing a metrics scraper onto 8080 gives it network access to **every HTTP route on that port**, not just `/metrics`. Protect the right to create or relabel pods in this namespace: a label selects a pod, not a person's identity.

Agent Substrate's node agent runs as root with host paths, and its workers run as root with `SYS_ADMIN` and `NET_ADMIN`. The agent runs inside gVisor on those workers.

`tenir-system` and every `tenir-runs-<team>` enforce the Pod Security level `restricted`. Each runs namespace has a quota: as many pods as the team's `atOnce`, with requests and memory limits at the run driver's own sizes, so a pod that asks for more, or names none, does not fit. A task's own CPU and memory come from its placement, which the gate checks against the accepted file, and the gate checks that a team's workloads fit its allocation together.

## Secrets

No secret value belongs in the record. `tenir install` prints placeholders for the keeper's Secrets, which ops fill in on the cluster.

| Secret | Where | Created by | Used by |
| --- | --- | --- | --- |
| `tenir-github-app`: Tenir's app ID, installation ID and private key, and the `tenir-verify` app's ID | `tenir-system` | Ops | Mounted into the keeper's pod |
| The engine's model, in the Secret that `tenir keeper --engine-model-secret` names: its `key`, its `url`, the `model`, and optionally the `provider`, `openai` or `anthropic` | `tenir-system`; optional, and read only when the keeper is started with that flag, which no manifest Tenir ships sets | Ops | Mounted into engine pods |
| The registry's push credential, of type `kubernetes.io/dockerconfigjson`, in the Secret the charter's `registry.pushSecret` names | `tenir-system` | Ops | Mounted into wrap Jobs, which push to `registry.wraps`, and into the keeper's pod when the charter names no `registry.readSecret` |
| The registry's read credential, in the Secret `registry.readSecret` names; without it, the keeper reads with the push Secret | `tenir-system`; optional | Ops | Mounted into the keeper's pod, which checks the images that a commit on `main` places, the declared images and, when Tenir's image is in that registry, the releases' tags with it |
| A pull secret for kubelet, in the Secret `registry.pullSecret` names | `tenir-system`; optional | Ops | Named on every service account of the `tenir` pack and on the wrap Jobs; Agent Substrate's `atelet` never reads it |
| The same pull Secret, once a team has an agent: a copy in `tenir-door` and one in each `tenir-runs-<team>` of a team with an agent | `tenir-door` and `tenir-runs-<team>` | Ops, in each namespace. Tenir writes none and copies none | Named on the door's account and on the team's session driver and scenario accounts, since the door's key relay and the session driver run Tenir's image there |
| Each crew's webhook, named in the charter's `notify`, with its `url` | `tenir-system` | Ops | Read by the keeper, by name |
| Each team's credentials, named in the charter, labelled `ax.io/credential: "true"` | `tenir-runs-<team>` | Ops | AX, and Agent Substrate's credential provider, which lets each team's atespace resolve the labelled Secrets of its own runs namespace and no other |
| `tenir-record-repository`: Argo CD's read access to the record | `argocd` | Ops | Argo CD |
| The snapshot store's keys, in the Secret that the charter's `snapshotStorage.secret` names, such as an S3 store's `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY` | Agent Substrate's namespace, `ate-system` by default; optional: a store that the plugin reaches with the pods' own identity needs none | Ops, with the rights they choose. Tenir writes none and reads none: preflight and onboarding check that it is there, from its metadata alone. A charter of Tenir 0.8.0 or 0.8.1 names a bucket, and its Secret, `ate-snapshot-store-keys`, stays as their onboarding wrote it | Read as environment by both object-store plugin sidecars, beside `atelet` on every node and beside `ate-api-server`, so every node holds what it holds |
| `ax-postgres`: AX's database password | `ax-system` | A one-time Job, when missing | AX and its database |
| The `tenir-verify` app's private key | The GitHub environment `tenir-verify` | Ops | The gate's workflow, on the default branch |
| A person's sign-in | Their own machine | `tenir login` | The CLI |
| `tenir-slack`: the Slack app's bot token and app-level token | `tenir-system`; only where the charter names a Slack channel | Ops | Mounted into the Slack process |
| `tenir-agent-model`: the agent's model `key`, and optionally its `model`, `provider` and `url` | `tenir-system`; likewise | Ops | Mounted into the agent |
| `tenir-slack-keeper`, `tenir-agent` and `tenir-agent-door`: the tokens the Slack process, the agent and the keeper know each other by | `tenir-system`; likewise | The Job `tenir-chat-tokens`, when missing | The keeper holds the first two; the Slack process, the first and the last; the agent, the last two |
| `tenir-console`: the `tenir` app's `client-secret` | `tenir-system`; only where the charter names a console | Ops | Mounted into the console |
| `tenir-console-keeper` and `tenir-console-agent`: the tokens the console presents to the keeper and to the agent | `tenir-system`; likewise | The Job `tenir-chat-tokens`, when missing | The keeper holds the first; the agent, the second; the console, both |
| The `tenir` app's client ID, as `client-id` in `tenir-github-app` | `tenir-system`; optional for Slack, needed by the console | Ops | The Slack process and the console read that key alone, never the app's private key |
| A person's sign-in from Slack | The Slack process's memory | The device flow, from Slack | The Slack process |
| A person's session in the console, and with `actForPeople` their GitHub sign-in | The console's memory | "Sign in with GitHub", in the console | The console |

Tenir reads no registry credential file and writes no registry credential Secret: ops make each one with the rights they choose, and the charter names it. A charter with the older `mustReuse.registry` uses the Secrets `tenir-registry-push` and `tenir-registry-read` that onboarding wrote up to 0.8; Tenir leaves them, and a `tenir-registry-pull` it wrote, where they are.

The keeper's account reads no Secret but the webhooks the charter names. It never holds the model key: only the Jobs that need it mount it. It holds the push credential only when the charter names no `registry.readSecret`, since it then reads the registry with `registry.pushSecret`; name a read-only Secret there to keep the push credential in the wrap Jobs alone. The keeper hands its GitHub token to `git` through the environment, never as an argument, and an error names only the `git` subcommand.

**The secret filter** removes known secret shapes, using gitleaks' rules and Stakpak's. Text passes through it before it reaches an engine job, before `/status` serves it, before the end of a trial's log goes onto a card, before a notification is posted, and before the agent's model sees what the agent read.

## Reach

A workload's **reach** is everything its agent may contact, and nothing else is reachable.

- Each placed workload has an AX gateway, generated at `platform/<cluster>/ax/gateways/<team>-<name>.yaml`. It allows HTTPS to the hosts the workload's reach names and to the hosts of its repositories. For its model credential, it allows HTTPS to the credential's host and replaces one header of each request with the credential's value.
- Agent Substrate's egress gateway enforces the gateway outside the sandbox. The sandbox's DNS resolves only the names a rule lists, so a host no rule names fails to resolve. The egress gateway logs the connections it refuses, and the keeper reads that log to report the refused hosts of each run.
- The agent never holds a credential. If the credential names an `env` variable, the agent gets that variable with the value `placeholder`, so that it sends the header at all; the gateway puts the real value in.
- The gate judges reach: a credential, host or repository host that the charter does not give the team is a `reach` change, which `tenir init`'s charter sends to ops.
- A trial runs with no credential.
- AX's server admits only pods labelled `tenir.dev/ax-client` in namespaces labelled `app.kubernetes.io/managed-by: tenir`. Engine pods may reach only the keeper's engine port, DNS, and port 443 on public addresses, plus what ops add for a model on a private network.

## Hold

`tenir hold --cluster lab` is ops' brake. Once it merges, the keeper opens and merges nothing and changes nothing in AX, and the gate refuses every change from Tenir and every new workload. The gate runs again when the default branch moves, so a hold reaches every open pull request at once. Runs go on, because CronJobs do not need the keeper. `tenir release --cluster lab` lifts it.

## The console

The console is the one part of Tenir that people reach from outside the cluster: ops make its Service reachable through their own ingress, or people open it through a port-forward. It runs in `tenir-system` as the Deployment `tenir-console` once the charter has a `console` entry, and keeps nothing but the sessions of the people signed in, in its memory. What each part holds, and what holds each "cannot":

| Holder | Holds | Can | Cannot | Held by |
| --- | --- | --- | --- | --- |
| Keeper | Tenir's key, as before, and the token it knows the console by | What [its account](#the-keepers-account) allows; also list the matters, prepare a change that someone asked for in the console, and start a run that someone asked for | Read the console's client secret, its token for the agent, a session or a person's sign-in | Its pod mounts `tenir-console-keeper` alone of the console's Secrets, and neither `tenir-console` nor `tenir-console-agent`, nor the model key or the Slack tokens: `the_console_mounts_only_its_own_secrets` and `the_chat_tokens_and_the_agent_s_doors_follow_slack_and_the_console`, in `crates/tenir-packs/tests/packs.rs`. Sessions and sign-ins stay in the console's memory: its client for the keeper, in `crates/tenir-console/src/keeper.rs`, sends the console's own token and a login, never a person's token. |
| Agent | The model key | Ask the keeper its read-only questions; call the model | Write anywhere; use the cluster's API, Slack or GitHub; see text that has not passed the secret filter | Its account has no rights and mounts no token, and its pod mounts neither a Slack token nor the GitHub App's key: `the_slack_process_and_the_agent_run_only_where_the_charter_puts_tenir_in_slack`. Its network rule, the NetworkPolicy `tenir-agent` in `packs/tenir/templates/agent.yaml`, reaches only the keeper's engine port 8081, DNS and HTTPS outside private ranges. The keeper's look endpoints only read, answer only the agent's token, and pass every answer through the filter: `only_the_agent_s_token_is_answered`, `a_secret_is_refused_by_its_kind` and `an_answer_passes_the_secret_filter_and_is_cut_to_its_limit`, in `crates/tenir-keeper/src/look.rs`. |
| Console | Its tokens for the keeper and the agent, the `tenir` app's client secret, and its sessions, in memory; with `actForPeople`, the GitHub sign-ins of the people signed in, in memory | Show what the keeper shows; ask the agent; ask the keeper for a run or a prepared change; with `actForPeople`, act on GitHub as a person who is signed in | Change the cluster; use Tenir's key, the model key or the Slack tokens | Its account has no rights and mounts no token, and its pod mounts its three Secrets alone: `the_console_mounts_only_its_own_secrets`. Its network rule lets it reach the keeper's port 8080, the agent's port 8090, DNS and HTTPS outside private ranges, and nothing else: the same test. What it asks the keeper for is a run, or a pull request that the gate judges: `a_change_that_tenir_prepares_opens_what_slack_s_prepare_opens`, in `crates/tenir-console/tests/acts.rs`. |
| A browser | A session's cookie | What its person may do | Read a token | The cookie is `HttpOnly`, and no page, header or log carries a token: `a_reader_of_the_record_gets_a_session_and_the_console_keeps_no_token`, in `crates/tenir-console/tests/signin.rs`. A form from another site does nothing: `a_form_from_another_site_or_sent_twice_does_nothing`, in `crates/tenir-console/tests/acts.rs`. |

No process holds two of Tenir's key, the model key, the Slack tokens and the console's client secret: each is a Secret that one pod mounts, as the render tests above show.

What a break-in gives:

- **At the console, without `actForPeople`:** the attacker reads what the console reads, starts runs of accepted workloads, has Tenir open pull requests, which the gate judges and a named person must approve, and spends the model's tokens. The GitHub tokens of people who sign in while the attacker is there pass through its memory before it forgets them.
- **At the console, with `actForPeople`:** also acting as the people who are signed in, for as long as their sessions live. Each action is still that person's pull request or review, which the gate judges and the changelog shows. Ops end it by turning the switch off, which makes the console forget every sign-in within twenty seconds, or by removing the console's entry.
- **Of a person's session:** looking, asking and asking for things as them, and with `actForPeople` acting as them on GitHub, until the session ends.

## What Tenir does not protect against

Each item below is true of the code today.

### People and GitHub

- **Ops.** Any one person in the charter's `people.ops` can change the charter, approve any change and answer any ops decision, alone. Tenir has no two-person rule. Whoever administers the record repository can change its ruleset and its environment, and whoever has `cluster-admin` can change the cluster around Tenir.
- **A stolen sign-in.** Tenir knows people only by their GitHub login. Whoever holds a person's GitHub session, or the sign-in the CLI keeps on their machine, acts as them.
- **Tenir's comments.** Tenir keeps some of its state in its own comments on pull requests: that it answered or refused a declaration, its card and the draft in it, which main a card was made on, what a trial of an image found. Anyone with write access to the record repository may edit or delete any comment, Tenir's included, and GitHub keeps Tenir as the author of a comment that someone else edited. So Tenir reads each comment as written by whoever wrote it last, as GitHub names them: a comment of Tenir's that another account edited is that account's and carries none of Tenir's marks, and a person's comment that someone else edited is not that person's. Such a writer cannot make Tenir take a mark, a card or a trial's result as its own, nor keep Tenir from saying what it says once on a pull request by writing its words first. They can edit or delete Tenir's comments, which takes back only what those comments said:
  - Its answer to a declaration: Tenir answers it again.
  - Its card: Tenir's latest card that nobody edited is the card, for the keeper and for `tenir accept` alike. When that card still holds for the image and for main as they are, Tenir posts nothing new and `tenir accept` commits from it. When it no longer holds, Tenir posts a new card, with one exception: when the person changed the workload's file after that older card, Tenir drafts nothing over the person's changes and posts no new card, and `tenir accept` stops; the way on is then a new declaration in a new pull request. When no card of Tenir's is left unedited, Tenir drafts and posts a new card, and until then `tenir accept` commits nothing and says why.
  - A trial's result in a card: the next card runs the trial again, rather than carry it.
  - A pull request Tenir closed whose comment saying so is gone reads as one a person closed, which that writer could have closed anyway.

  Tenir reads who last edited each comment from GitHub with the comments themselves. A comment whose editor GitHub does not name reads as nobody's, and the other comments are read as they are. When GitHub does not answer the read, the keeper's pass that needed it stops for that tick, for every open declaration and not for that pull request alone, and runs again on the next tick.
- **A repository where GitHub does not enforce the gate.** Without the ruleset and the environment, which some plans allow on a private repository, nothing on GitHub stops a merge or a push to the default branch that the gate never passed, by a person with write access or by Tenir's identity, and anyone who holds the gate's key can post a passing `tenir/verify`. The keeper holds the limit instead: it judges each commit on the default branch with the gate's own judgement, as the pull request that brought it, before Argo CD may apply it, and pins Tenir's two Argo CD applications to the last commit that passed. A commit that did not pass is not applied: the cluster stays on what passed, ops get a decision, and Tenir changes nothing until the default branch passes again. Only someone with rights in the cluster can move the pin.
- **Who pushed is what GitHub's activity says.** The gate's workflow reads who pushed to a pull request's branch from the repository's activity: each push, force push and the branch's creation, since the branch was last created. Being the author then meets a crew's need only when the opener and each of them are in that crew, and a pull request that Tenir's identity pushed to is judged as Tenir's, so a commit someone else pushes onto a person's pull request needs an approval from the crew. Tenir never pushes onto a person's pull request: its draft of a declaration is in its card, and `tenir accept` commits it in the person's name. What this does not cover:
  - A pull request from a fork. Its pushes are not in the repository's activity, so who pushed is not known and being its author meets no need: it always needs an approval.
  - What GitHub no longer keeps. A push older than the activity GitHub keeps is not seen. A pull request whose activity names nobody, or names an account GitHub no longer has, is judged as one from a fork, but one whose older pushes alone have aged out is judged by the pushes that remain.
  - Tenir's rules for what others pushed. Once Tenir's identity has pushed to a pull request, all of it is judged as Tenir's, including what its opener and others put in it. Tenir pushes only onto pull requests it opened, but anyone with write access may push onto those.
  - Approvals. An approval counts as before, from anyone in the crew but the opener and Tenir's bot, including someone who pushed to the pull request.
  - Tenir's card. Only a card that the charter's bot wrote counts, and a card edited after Tenir posted it gives nothing to commit, since anyone with write access may edit a comment, as the item on Tenir's comments says. `tenir accept` commits only files under the workload's directory, and the gate judges the result.
- **An administrator and the gate's key.** The environment `tenir-verify` holds the `tenir-verify` app's key and admits the default branch alone, as the gate guide and `tenir onboard` set it. GitHub returns it with `can_admins_bypass: true`, its default, and `tenir onboard` leaves it so. By GitHub's documentation, an administrator's bypass acts only on jobs that wait for a reviewer or a timer, and this environment has neither: a job from another branch is refused, not held. So the setting gives nothing here today; it would once someone adds a reviewer or a wait. An administrator can still change the environment's branches, or the ruleset, and then post `tenir/verify` as the app on any pull request. Not tried on GitHub.
- **The judging image by tag.** The gate's workflow runs Tenir's image, and the image of the release it judges with, by tag, not by digest. Whoever can push a tag to that image repository decides what judges every pull request. So does whoever may set the record's variables, through `TENIR_IMAGE_REPOSITORY`, which names that repository.
- **The gate is proven on GitHub on one repository.** Every case of the gate's fixtures ran as a pull request on one private record repository, with the two apps, the environment and the ruleset, on release 0.6.0. The keeper inside the cluster built a platform through them there. A case that needs three people has not run on GitHub, and one whose placed images are made up fails closed, since the gate cannot read them.
- **Secrets committed to the record.** The gate does not look for secrets in a pull request. A secret committed to the record stays in its history.
- **One approval builds the platform.** On a cluster that holds nothing but what `tenir install` applied, Tenir builds the whole platform in one pull request. Each step is still judged by its own class, but one approval from ops covers them all, and Argo CD applies each step's objects as soon as the earlier steps' objects are healthy, without waiting for Tenir's own checks of them. A failure midway leaves more of the platform applied than a build step by step would, until its undo merges. On a cluster whose own Argo CD Tenir reuses, Argo CD's retries can also apply the steps after a failed one, before Tenir's check sees the failure.

### The gate without a ruleset

The gate runs on GitHub's own runners, `ubuntu-latest`, so no runner of the person's holds anything of theirs. Where the record's owner's plan allows no environment and no ruleset on a private repository, as on a free account, `tenir onboard` adds neither and says so. The `tenir-verify` app's key is then a secret of the repository, not of an environment that only the default branch may use. GitHub lets anyone with write access push to the default branch, merge a pull request whose check did not pass, or read that key from a workflow of their own and post the check as the app. The keeper is what keeps a commit that did not pass from reaching the cluster. It judges each commit by who GitHub says brought it. When GitHub does not say, the keeper asks again for five minutes, applies nothing newer meanwhile, and then judges the commit as one nobody vouches for. Before the first build Argo CD has applied no commit, so the keeper trusts `main` as it finds it, pins Argo CD there, and judges every later commit. On such a record, everyone with write access is trusted with the gate's key.

### The keeper and the Jobs it starts

- **A keeper that is taken over** can act as Tenir on GitHub: push branches, open and comment on pull requests, and merge those the gate passed. It can create, change and delete anything in AX for every team, run commands in every task that has `debug: true`, start runs of any workload, and read most of the cluster. It cannot change Kubernetes objects outside its namespaces, or get a change past an enforced gate.
- **Jobs in `tenir-system` can mount its Secrets.** The keeper's account cannot read the model key or the registry push credential, but a Job it creates in `tenir-system` can mount them, and Kubernetes checks no right of the keeper's for that. So can a Job mount Tenir's own GitHub App key. Such a Job can also run under any service account of `tenir-system`, `tenir-chat-tokens` among them, which may create Secrets there.
- **A run's Job is the keeper's to write.** The keeper may create Jobs in every runs namespace, and Kubernetes does not check what such a Job holds. A keeper that is taken over could make one that mounts a team's credential.
- **`patch` on every Job.** `tenir-trial` may patch every Job in `tenir-system`, and each team's `tenir-run-driver` every Job in its runs namespace, because a run writes its result onto its own Job and Kubernetes cannot narrow `patch` to one Job with a generated name. A trial or run driver that is taken over can rewrite other runs' results.
- **The keeper reads most of the cluster.** Every core object but Secrets, ConfigMaps and pod specs included, and every object of the API groups its reader role lists. A value that an application keeps in a ConfigMap, or sets inline in a pod's environment, is readable by the keeper.
- **The keeper's general endpoints have no sign-in.** A caller that can reach 8080 (including through port-forward) can still read state and start a run of any workload. NetworkPolicy is not Tenir account login or team authorization; those need separate keeper enforcement. The Slack and console routes retain their own caller-token checks, and only the console token can read the run-log route.
- **Tenir's own image by tag.** When `tenir install` is given no `--image`, the keeper's Deployment names Tenir's image by its release tag, and whoever can push that tag decides what runs as the keeper. Pass `--image` with a digest to avoid it. When Tenir moves itself to a newer release, it names the image by digest.

### AX and Agent Substrate

- **AX checks no caller.** Its API has no authentication or authorisation. Its only guard is the network policy that admits pods labelled `tenir.dev/ax-client` in namespaces labelled `app.kubernetes.io/managed-by: tenir`, so anyone who can create such a pod in such a namespace reaches it. The keeper and the run drivers are trusted for every team's tasks: teams are kept apart by Tenir's code, not by AX.
- **AX reads every Secret of the namespaces it is given**: its own and each team's runs namespace, where the teams' credentials are. Since it checks no caller, anything that reaches AX may use what AX can read. AX is also a global owner of Agent Substrate.
- **Commands in scenario tasks.** Every identity on the router's list, AX's server and the keeper, can run commands in every task that has `debug: true`. Tenir sets it only on scenario runs.
- **A run's result comes from its log.** AX's runner writes its exit record into the same log stream as the agent's own output. An agent can print a line that looks like the record, so a run's result is only as trustworthy as the agent that produced it.
- **Teams share one worker pool.** A run driver reads its task's lines from the worker pool's log, which takes `get` on `pods/log` in the whole worker namespace, and that log holds every team's runs. Nothing gives people access to the runs namespaces or the worker namespace, and nothing forbids ops from giving it either.
- **Agent Substrate's privileges.** Its node agent runs as root with host paths, and its workers as root with `SYS_ADMIN` and `NET_ADMIN`. gVisor alone separates the agent from the worker. Tenir does not protect against a sandbox escape.
- **The installer's cluster-wide binding stays.** `tenir-agent-substrate-installer` binds `cluster-admin` to `agent-substrate-installer` in `tenir-install` for good, not for the length of one Job, because Agent Substrate's upgrades run under it again. A pod under that account has `cluster-admin`; only a change merged under `system/`, or someone who can create pods in `tenir-install`, starts one. `tenir-install` enforces no Pod Security level. Uninstalling Tenir leaves the binding in place: [uninstalling](guides/uninstalling.md) says how to delete it.

### Reach, secrets and the network

- **Reach is by host name.** A workload that may reach a host may reach every path and API on it. Every request it sends to its credential's host carries the credential: the agent cannot read the key, but it can use it for anything the key allows there. A repository's host is reachable as a whole.
- **Trials reach what the declaration names.** A trial runs a declared image once, under the draft allocation and with no credential, with HTTPS reach to the hosts its declaration names, before the gate has judged them. A member of a team can have an image run with reach the charter does not give the team.
- **Network policies need a network plugin that enforces them.** AX's only guard and the engine pods' limits are Kubernetes network policies, which do nothing where the cluster's network plugin does not enforce them. On kind, whose default plugin does not apply them to traffic to a node's own address, an engine pod can reach the Kubernetes API server's port. It holds no token, and its account has no rights.
- **The secret filter matches patterns.** Run and workload responses filter text fields, including old Job results, failure details and proof evidence, when read. Trial cards and repair or diagnosis evidence redact excerpts before publishing them. The filter finds known credential shapes, not all secrets or confidential text. It does not erase source logs, sanitize arbitrary Kubernetes API access, or rewrite old PRs or Git history; rotate a credential that was exposed.
- **Token spend is not capped.** A run has a time limit, and the model provider's own limits on the team's key apply. Nothing in Tenir or the platform meters tokens.
- **What images contain is not judged.** Tenir pins every image by digest, and the keeper checks that a wrapped image is the original plus exactly AX's runner layer. Tenir does not scan images, or judge what an agent does inside its reach.

### Drafts and the model

- **A draft can be steered by its image.** A draft rests on what the image says about itself in its labels and, with a model key, on a model's reading of text that the image's author controls. The engine cannot act, its output is typed and validated, and the gate judges the result against the charter. But within the team's own limits, what the person accepts is what runs. Read the card before you accept.

### Slack

- Everyone in a channel the charter names reads what Tenir says about the cluster. The secret filter takes out what looks like a secret; it does not know what is merely confidential, so an answer can repeat names, hosts and lines of logs to everyone there.
- Text in a thread, a log or a README can mislead the model into a wrong answer. It cannot make Tenir change anything: a change is a pull request that the gate judges.
- Anyone in a named channel can start a run of an accepted workload at a time nobody planned.
- Whoever takes over someone's Slack account can act as them while their sign-in lasts. Setting `actForPeople` back to `false` ends that for everyone.
- Slack, and the agent's model provider, see the threads where Tenir is mentioned and what the agent read to answer.

### The console

- **An address that people reach.** The console is the first of Tenir's parts that people reach from outside the cluster, and ops choose how. Its sign-in is its only door, and a fault in it can be reached from wherever ops open the console.
- **Everyone who can read the record sees the whole cluster** there: every team's workloads, hosts and people, as the record itself shows them. There is no view for one team.
- **A session is a key.** Whoever takes a person's session cookie looks, asks and asks for things as them until it ends, and with `actForPeople` acts as them on GitHub. Setting `actForPeople` back to `false` makes the console forget every sign-in within twenty seconds.
- **The client secret in the cluster.** With it, and a code that GitHub gave someone, an attacker can finish that person's sign-in. It is in one Secret, mounted into the console alone.
- **Anyone who can read the record can start a run** of an accepted workload, at a time nobody planned, and spend its team's share and model tokens.
- **The keeper's open endpoints stay open.** The console opens them to nobody new, but it does not close them.
- **The console's memory is all it keeps.** A restart signs everyone out, and an exchange in the ask box ends with its page.

### Availability

- **One waiting change stops the rest.** While one of Tenir's changes waits for its gate or an approval, the keeper places, proves and repairs nothing else. It still drafts declarations, checks runs and tells crews. A slow approval delays every repair. A change that no longer means anything does not wait: the keeper withdraws it, with a comment that says why. It does so only for its own app's pull requests, and only in these cases:
  - a decision about a refused commit that `main` no longer holds. While `main` holds the commit, the decision stays, whatever is pushed to its branch;
  - a placement, proof, switch, pause, repair or decision of a workload that the record no longer holds;
  - a change that takes a workload off the platform, once the record accepts that workload again or `main` no longer places it. While `main` places a workload that the record does not accept, its change stays, and a withdrawn one opens again when the workload is to come off again;
  - a change made on a commit that `main` no longer holds. Merging it would bring that history back, so it is withdrawn even when its gate passed;
  - a change reopened while the record still holds its decline, and the record of a decline whose change was reopened.

  When GitHub does not answer, or the keeper cannot tell, the pull request stays. So does a decision that a person answered.
- **Moving `main` back undoes a "no".** A person who closes one of Tenir's pull requests declines it for the history it was made in. Whoever can force-push `main` back past the commit it was made on frees its branch, and Tenir may open the change again. The new pull request needs the same approvals.
- **A hold stops Tenir, not the work.** Scheduled runs go on while the charter is held, and Argo CD puts back a CronJob that someone suspends by hand. A workload's scheduled runs stop when its team retires it, or when a decision about it is answered with `pause`, once Tenir's change for it has merged. A run that someone asks for, through `tenir run`, Slack, the console or the keeper's endpoint, does not start while the charter is held or the workload is paused, as the keeper's last tick read the record. A run started some other way does: a Job that someone with rights in the runs namespace makes from the CronJob is not Tenir's to refuse.
- **An upgrade pauses runs.** Once an upgrade's `pause` step has paused the runs, and until the upgrade resumes them, the keeper refuses a run that someone asks for, with `409 Conflict`. This is by design. On GKE, a run asked for in the last seconds of an upgrade was refused, and one asked for 40 seconds later ran.

### Not yet proven

- Tenir has been run on one arm64 node of kind, on one amd64 node of Google Kubernetes Engine, and, with release 0.8.2's `tenir onboard`, on two amd64 nodes of GKE, where the platform spread over both: not on more nodes, or on a production cluster. No sandbox has been seen to resume on another node than the one it was snapshotted on.
- The keeper inside the cluster, as `tenir install` deploys it, has built a platform and kept a task on kind, with release 0.6.0, from `main` as one pull request on 2026-11-29, and with `tenir onboard` from `main`, on 2026-11-30; and on GKE with `tenir onboard` from `main`, on 2026-12-02 and 2026-12-03. On GKE the cluster's default storage class was changed first, because Agent Substrate's database asks for a 500 GiB disk. No other Kubernetes has been tried. The end-to-end scenarios run the keeper in the suite's own process, under the keeper's own account; release 0.5.0's 18 passed in one run on a fresh kind cluster.
- One upgrade has run on a cluster: on the same GKE node, on 2026-12-04, a test build of Tenir moved itself, then Agent Substrate and its workers from v1.0.0 to v1.0.1, in the order that [upgrading](guides/upgrading.md#an-upgrade-on-gke) gives. It was a patch release, so the database's schema did not change. No upgrade that migrates a database (a minor release) has run on a cluster, and no undo or restore has either ([#193](https://github.com/tenir-dev/tenir/issues/193)). The case where the new keeper does not start is tested against a local Git host only.
- The keeper refusing a commit on `main` that did not pass the gate has been seen on GKE once, with a commit that the gate cannot read (`sandbox: none` in the charter). The other reasons to refuse are tested against stand-ins.
- Agent Substrate's snapshots have been written, by Agent Substrate itself, to one S3-compatible store: RustFS, run by the test in the cluster, over plain HTTP. That was in the form of 0.8.0 and 0.8.1. Through the charter's new settings, one store has been tried on a cluster, on 2026-12-10: a Cloud Storage bucket through its S3 interface, over TLS, which refused the plugin's uploads with `403` ([#184](https://github.com/tenir-dev/tenir/issues/184)), so no snapshot was written. No other bucket has been tried.
- The engine has been run against a stand-in model, not against real models.
- CI's job `door` runs the real Envoy and the real session driver's server, and the suite scenario `agent-first` has run on a real Agent Substrate. Not shown on a cluster: an actor, an agent's session, calling an agent; the door keeping its routes while a team's leading session driver changes; and a registry that asks for a sign-in, where the pull Secret in `tenir-door` and in a team's runs namespace is what lets the key relay's and the driver's pods start.
- A run that goes over its memory limit is read as such only when its sandbox says so. On a kind cluster in Rancher Desktop, the kernel kills gVisor's own process instead, AX reports that the sandbox exited, and Tenir sees a run that failed: it runs it twice more, then asks the team without naming memory or the allocation. On Docker Desktop the same run is read as memory.
