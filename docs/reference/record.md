# The record

Generated from the schemas under `schemas/` by `cargo test -p tenir-record schema` with `TENIR_UPDATE_SCHEMAS=1`. Do not edit it by hand.

## `charter/<cluster>.yaml`

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `allocations` | object | no | Each team's share of the cluster, and the `draft` allocation. |
| `authority` | map of `Authority` | yes | For every class of change, whether Tenir may make it alone, must ask the owning crew, or must never make it. `model-climb` and `model-expose` may be left out, and are then read as `ask`. |
| `bot` | `Login` | yes | The login that Tenir's pull requests come from. |
| `callers` | object | no | Who may be named as a caller of each team's agents, models and services, besides the team's own workloads. A caller outside it is a change of the class `reach`, which goes to ops. |
| `checkpoints` | `Checkpoints` | no | Where the models' files are kept on the cluster, and what reads them where they are published. |
| `cluster` | `Name` | yes | The cluster this charter governs. It names the file: `charter/<cluster>.yaml`. |
| `console` | `Console` | no | Tenir's console, in this cluster. Without it, no console runs. |
| `credentials` | object | no | What each credential named under `reach` is, by name. |
| `databaseVolume` | `DatabaseVolume` | no | The volume of Agent Substrate's database, which its installer makes once, on a new install. Without it, 500Gi from the cluster's default StorageClass. |
| `gpus` | object | no | What each type of GPU on the cluster is, by the name that the allocations and the models use for it. A model runs on a type that is described here. |
| `imageCredentialProvider` | `ImageCredentialProvider` | no | The nodes' image credential provider, for a registry that asks the nodes to sign in. Without it, Agent Substrate pulls sandbox images anonymously. |
| `kind` | `CharterKind` | yes |  |
| `mayRun` | list of `MayRun` | yes | The kinds of workload that may run on the cluster. |
| `mustReuse` | `MustReuse` | no | What Tenir must reuse instead of installing its own. |
| `notify` | `Notify` | no | The secrets that hold each crew's webhook address. |
| `people` | `People` | yes |  |
| `pins` | list of `Pin` | no | Components that must stay where they are. |
| `reach` | object | no | What each team's workloads may reach. |
| `registry` | `Registry` | no | The registry Tenir pushes the images it builds to, the Secrets it uses there, and where pack images are pulled from. Without it, Tenir wraps no team's image. |
| `services` | `Services` | no | What the services of every team share. Without it, the nodes pull their images as they are set up to. |
| `slack` | `Slack` | no | Tenir in Slack. Without it, Tenir is in no channel. |
| `snapshotStorage` | `SnapshotStorage` | no | Where Agent Substrate keeps sandbox snapshots: its own storage settings and its object-store plugin's environment, which Tenir passes on unchanged. Its keys are not in the record: ops make them where the plugin reads them. |
| `state` | `CharterState` | no | `held` stops every change from Tenir until ops sets `active` again. |
| `version` | `Version` | yes |  |

### `Allocation`

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `atOnce` | integer | yes | How many runs of tasks may exist at once. Nothing else counts here: an agent's sessions and a service's copies count by their CPU and memory. |
| `cpu` | `Quantity` | yes |  |
| `expiresAfter` | `Duration` | no | How long a draft workload lives. Only the `draft` allocation has it. |
| `gpus` | object | no | The GPUs that the team's models may hold at once, all together, by type. A model takes its CPU and memory from what the charter's `gpus` give with each GPU, not from `cpu` and `memory` here. Only a team's allocation has it. |
| `memory` | `Quantity` | yes |  |
| `proofs` | `Proofs` | no | What proving the team's models may cost. Without it, ops approve what is proven: each version, more copies of one on trial, and other classes for it. Another try of the same asks nobody. Only a team's allocation has it. |
| `sessions` | integer | no | The most sessions that the team's agents may have at once, running or suspended, all together. Without it, the charter sets no cap. Only a team's allocation has it. |

### `Authority`

One of: `alone` or `ask` or `never`.

### `BucketName`

An S3 bucket's name.

One of: string.

### `Callers`

Who may be named as a caller of one team's agents and models, besides the team's own tasks and agents, which need no entry.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `namespaces` | list of `Name` | no | Pods in these namespaces, whatever service account they run as. |
| `teams` | list of `Name` | no | Tenir tasks and agents of these teams. |

### `CharterKind`

One of: `Charter`.

### `CharterState`

One of: `active` or `held`.

### `Checkpoints`

Where the files of the models are kept on the cluster, and what reads them where they are published. Without it, each copy of a model downloads its own files, from places that ask for no sign-in.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `readSecret` | `Name` | no | The Secret that reads a model whose files ask for a sign-in. Ops make it, in `tenir-system` and in each `tenir-models-<team>`. Tenir never copies it. |
| `storageClass` | `StorageClassName` | no | A StorageClass whose volumes many nodes can mount at once (ReadWriteMany). With it, Tenir downloads a model once into a volume of its team's, and the pods that serve it reach no network of their own. |

### `Console`

Tenir's console: pages in the cluster where whoever can read the record repository signs in with GitHub, sees what Tenir keeps, asks it, starts runs and has Tenir prepare changes. Ops make its address reachable.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `actForPeople` | boolean | no | Whether a person who is signed in may act there in their own name, as the CLI would: answer, accept, approve, pin, hold, release and retire what the charter lets them. Without it, the console keeps no one's GitHub sign-in. |
| `address` | `ConsoleAddress` | yes | Where people open it, and where GitHub sends them back once they have signed in: HTTPS, or HTTP on the machine's own address for a port-forward. |

### `ConsoleAddress`

Where people open the console: `https://` and a host, or `http://127.0.0.1` and a port for a port-forward.

One of: string.

### `Credential`

A credential: a Secret of its name in each team's runs namespace, `tenir-runs-<team>`, labelled `ax.io/credential: "true"`, which ops create. The egress gateway puts its value into one header of the requests to one host, so the task never holds it.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `env` | string | no | The environment variable that the agent reads its key from. It gets a placeholder, so that the agent sends the header at all. |
| `header` | string | no | The header it replaces. |
| `host` | `Host` | yes | The host whose requests get it, named without a wildcard. |
| `key` | string | no | The Secret's key that holds the value. |
| `prefix` | string | no | What goes before the value, such as `Bearer` and a space for `Authorization`. |

### `DatabaseVolume`

The volume of Agent Substrate's bundled PostgreSQL. The installer makes it on a new install, and an installed platform keeps it as it was made.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `size` | `Quantity` | no | Its size, at least 1Gi. Without it, upstream's 500Gi. |
| `storageClass` | `StorageClassName` | no | The StorageClass it is made from. Without it, the cluster's default. |

### `Date`

A date written as YYYY-MM-DD.

One of: string.

### `Duration`

A length of time such as 90s, 10m, 72h or 1h30m.

One of: string.

### `GitOps`

One of: `argo-cd`.

### `GpuType`

One type of GPU on the cluster, as ops describe it.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `cpuPerGpu` | `Quantity` | yes | How much of the node's CPU goes with each GPU. |
| `memory` | `Quantity` | yes | The memory of one GPU. |
| `memoryPerGpu` | `Quantity` | yes | How much of the node's memory goes with each GPU. |
| `nodes` | map of string | yes | The labels of the nodes that have this GPU: a node with all of them is one. |
| `perNode` | integer | yes | How many of these GPUs one node has. |

### `Host`

A host name such as api.github.com.

One of: string.

### `ImageCredentialProvider`

The kubelet's image credential provider, as it is set up on the nodes. Agent Substrate's `atelet` uses it to pull sandbox images.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `binDir` | `NodePath` | yes | The folder of the provider's plugins on the nodes. |
| `config` | `NodePath` | yes | The provider's config file on the nodes. |

### `Login`

A GitHub login, or an app's bot such as tenir[bot].

One of: string.

### `MayRun`

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `sandbox` | `Sandbox` | yes |  |
| `type` | `WorkloadType` | yes |  |

### `MustReuse`

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `gitops` | `GitOps` | no | The GitOps engine already on the cluster. Without it, Tenir installs Argo CD. |
| `prometheus` | `PrometheusAddress` | no | The Prometheus already on the cluster, by its address. Tenir reads how fast the models answer from it. Without it, Tenir installs a small one with the first model. |
| `registry` | `RegistryPath` | no | The older form of `registry`: one registry that Tenir pushes the images it wraps to and pulls every pack image from, with the Secrets tenir-registry-push and tenir-registry-read. A charter names the registry here or under `registry`, not both. |

### `Name`

Lowercase letters, digits and inner hyphens, as in a Kubernetes namespace.

One of: string.

### `NodePath`

An absolute path on the cluster's nodes.

One of: string.

### `Notify`

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `ops` | `Name` | no | The secret that holds the ops crew's webhook address. |
| `teams` | object | no | For each team, the secret that holds its webhook address. |

### `People`

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `ops` | list of `Login` | yes | The ops crew. At least one person. |
| `teams` | object | no | The AI crew, by team. |

### `Pin`

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `component` | `Name` | yes | The component, by the name of its pack. |
| `reason` | string | no |  |
| `until` | `Date` | no |  |
| `version` | string | yes | The version or commit it stays at. |

### `PrometheusAddress`

Where the cluster's Prometheus answers, such as `http://prometheus.monitoring.svc:9090`.

One of: string.

### `Proofs`

What proving a team's models may cost.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `gpuHoursPerWeek` | integer | yes | The most hours of GPU time that proofs may take in a week, all of the team's models together. One GPU for one hour is one. |

### `Quantity`

A Kubernetes quantity such as 4, 500m or 8Gi.

One of: string or number.

### `Reach`

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `credentials` | list of `Name` | no | Credentials the team's workloads may have injected, by name. |
| `hosts` | list of `Host` | no | Hosts the team's workloads may call. |

### `Registry`

The registry, as the user set it up: Tenir pushes what it builds there, with a Secret the user made, and pulls pack images from a mirror only when the charter names one. The Secrets are in Tenir's namespace, `tenir-system`, of type `kubernetes.io/dockerconfigjson`. Tenir reads none of their values itself: the pods that use them mount them.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `mirror` | `RegistryPath` | no | Where every pack image is pulled from, under the digest the release pins. The user copies the images in, with `tenir copy-images` if they like. Without it, each image is pulled from where the release pins it. |
| `pullSecret` | `Name` | no | The Secret that Tenir's service accounts name for kubelet's pulls. Without it, the nodes pull as they are set up to. With agents, the user makes this Secret in `tenir-door` and in each team's `tenir-runs-<team>` too, since the door's key relay and each team's session driver run Tenir's image there; Tenir writes none and copies none, and says where a pod cannot pull Tenir's image. With models whose files are fetched into volumes (`checkpoints.storageClass`), in each `tenir-models-<team>` too, where the fetch runs Tenir's image. A failed step's evidence can hold the kubelet's message about such a pull, with the image and the registry's answer, scrubbed of credentials, and that evidence is written into the record. |
| `pushSecret` | `Name` | yes | The Secret that the wrap Jobs push to `wraps` with. |
| `readSecret` | `Name` | no | The Secret that the keeper reads `wraps`, the declared images and Tenir's releases with. Without it, `pushSecret`. |
| `wraps` | `RegistryPath` | yes | Where Tenir pushes the images it builds: each team's wrapped image. |

### `RegistryPath`

A registry path such as registry.example.com/acme/agents.

One of: string.

### `Sandbox`

What a workload runs in: `gvisor` for a task and an agent, which are a team's own code, and `none` for a model and a service. For a model, `none` means that no code of the team's runs there. For a service it means that the team's code runs there with no sandbox around it.

One of: `gvisor` or `none`.

### `Services`

What the services of every team share.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `pullSecret` | `Name` | no | The Secret that pulls the services' images, of type `kubernetes.io/dockerconfigjson`, for a registry that asks for a sign-in. Ops make it in `tenir-trials`, in the `tenir-services-<team>` of each team, and in `tenir-system`, where the keeper reads the images' configurations with it. Without it, the nodes pull as they are set up to. |

### `Slack`

Tenir in Slack, for a cluster whose team created Tenir's Slack app.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `actForPeople` | boolean | no | Whether a person who connected their account at the Git host may act from Slack, in their own name. Without it, Tenir only tells, answers and prepares there. |
| `channels` | list of `SlackChannel` | yes | The channels Tenir speaks and answers in. Everyone in them reads what Tenir says about this cluster. |

### `SlackChannel`

A Slack channel's id such as C0123456789.

One of: string.

### `SnapshotBucket`

A bucket in an S3-compatible object store, the form that Tenir 0.8.0 and 0.8.1 write. The cluster's object-store sidecars reach it at the endpoint, with the keys of the Secret `ate-snapshot-store-keys`. Tenir passes it on as the settings `storage.bucketName` and `storage.snapshotLocation`, and the plugin's environment `ATE_STORAGE_BACKEND=s3`, `AWS_ENDPOINT_URL`, `AWS_REGION` and `AWS_S3_USE_PATH_STYLE=true`.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `bucket` | `BucketName` | yes | The bucket, which must exist. |
| `endpoint` | `StorageEndpoint` | yes | Where the object store answers, such as `https://objects.example.com`. |
| `region` | `StorageRegion` | no | The store's region. Without it, `us-east-1`, which stores with no regions of their own accept. |

### `SnapshotSettings`

Agent Substrate's storage settings and the environment of its object-store plugin, under their own names, which Tenir passes on unchanged and keeps no list of: which stores the plugin speaks is upstream's to say.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `plugin` | map of string | no | The environment of both object-store plugin sidecars, such as `ATE_STORAGE_BACKEND` and the variables its backend reads. Without it, the plugin's default backend, with the pods' own identity. |
| `secret` | `Name` | no | A Secret that ops made in `ate-system`, whose keys become the plugin's environment too, such as an S3 store's `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`. Tenir checks that it is there and never reads it. |
| `settings` | map of string | yes | The installer's storage settings: `storage.snapshotLocation`, which is needed, such as `s3://acme-snapshots/`, and the others of the `storage.` group, such as `storage.bucketName` and `storage.transferGSAName`, and `gcp.projectID`. |

### `SnapshotStorage`

Where Agent Substrate keeps sandbox snapshots, in one of two forms: Agent Substrate's own settings, passed on unchanged, or the bucket of an S3-compatible store that Tenir 0.8.0 and 0.8.1 write.

One of: `SnapshotSettings` or `SnapshotBucket`.

### `StorageClassName`

The name of a Kubernetes StorageClass.

One of: string.

### `StorageEndpoint`

Where an S3-compatible object store answers: `https://` or `http://`, a host and an optional port.

One of: string.

### `StorageRegion`

An object store's region, such as `us-east-1`.

One of: string.

### `Version`

The version of every record file. A change to the shape of a file after the first tagged release comes with a new version and a migration note.

One of: `v1alpha1`.

### `WorkloadType`

The kinds of workload: a task runs to its end, an agent serves HTTP until it is retired, a model answers prompts until it is retired, and a service answers HTTP requests until it is retired.

One of: `task` or `agent` or `model` or `service`.

## `workloads/<team>/<name>/workload.yaml`

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `allocation` | `WorkloadShare` | no | What the workload may use, out of the team's allocation: one run of a task, one running session of an agent, one copy of a service, or the whole of a model. |
| `askFirst` | list of `AskFirst` | no | What Tenir must ask the owner before changing. Without it, a task asks about its image, model, tools, hosts and repositories, an agent about its image, model, tools, hosts, agents and callers, and a service about its image, hosts and callers. A model has none: its team accepts each change of its file. |
| `image` | `ImageRef` | no | The image of a task, an agent or a service, which must have one. A declaration may name a tag; an accepted workload is pinned by digest. Where the charter names a registry, an accepted agent's image is under it: Tenir copies a declared image there by its digest, and the gate refuses an agent's file that names an image outside it. A model has `model` instead. |
| `keep` | `Keep` | no | What each session of an agent keeps. Only an agent has it. |
| `kind` | `WorkloadKind` | yes |  |
| `model` | `Model` | no | The model to serve. Only a model has it, and must. |
| `pass` | `PassRule` | no | How many runs of each scenario must pass, out of how many. For a service, how many of the last rounds of its checks, out of at most 20. |
| `reach` | `WorkloadReach` | no | What a task or an agent may reach, or the `hosts` that a service may. A model reaches nothing. |
| `run` | `Run` | no | How a task runs. An agent, a model and a service have `serve` instead. |
| `serve` | `WorkloadServe` | no | How an agent is called, per session or per tenant, how a service is called, or who may call a model, which has `callers` here and nothing else. A task has none. |
| `settings` | map of string | no | The environment variables of every copy of a service, each a text. A change of one is a new version of the service. They are read by whoever reads this repository, so never write a secret here: ops give it as a credential. Tenir sets `PORT` itself. Only a service has them. |
| `team` | `Name` | yes | The team that owns the workload. It names the directory: `workloads/<team>/<name>/`. |
| `traffic` | map of `TrafficClass` | no | The classes of a model's calls, by their names. The order is their priority: when there is no room for all, the first class with an `slo` is served first, and a sheddable one after all of those. A model has at least one class with an `slo`, and only a model has any. |
| `type` | `WorkloadType` | yes |  |
| `version` | `Version` | yes |  |
| `whileOpen` | `WhileOpen` | no | What runs while a decision about the workload is open. A model has none, and a service is never paused: both go on answering. |

### `AnswerTime`

How long one answer may take, such as 300ms, 2s or 1m30s.

One of: string.

### `AskFirst`

One of: `image` or `tools` or `hosts` or `repositories` or `model` or `agents` or `callers`.

### `Caller`

A caller: team/name for a Tenir workload. For an agent or a model, also pod:namespace/account for a pod's service account. For a service, also namespace:name for every pod of a namespace.

One of: string.

### `Duration`

A length of time such as 90s, 10m, 72h or 1h30m.

One of: string.

### `GitUrl`

An https:// Git address with no credentials in it.

One of: string.

### `Host`

A host name such as api.github.com.

One of: string.

### `ImageRef`

A container image, pinned by digest once accepted: registry/repository@sha256:…

One of: string.

### `Keep`

What each session of an agent keeps.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `files` | list of `KeptDir` | no | The directories that are to survive a suspend, a new version, a replaced worker and a Substrate upgrade. Nothing else is to. They survive a suspend and the resume after it, and a worker's end: the session is suspended before its worker goes, and resumes on another with them. A session that crashes goes back to them as of its last save. |
| `saveEvery` | `Duration` | no | How often a session that never goes idle is saved: a suspend that waits until its files are in storage, at the session's first moment with no request in flight once it has run this long. Without it, 1 hour. |

### `KeptDir`

An absolute directory that a session keeps, such as /data.

One of: string.

### `Latency`

A short time such as 50ms, 1s or 1.5s.

One of: string.

### `Model`

The model to serve.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `name` | `Name` | no | The name that callers send as `model`: at most 30 lowercase letters, digits and inner hyphens, starting with a letter. |
| `source` | `ModelSource` | yes | Where the model's files are. A declaration may leave the revision of one on Hugging Face out, or name a branch; an accepted model names the full commit. |

### `ModelAllocation`

What a model may use, out of the team's allocation.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `gpus` | object | yes | The most GPUs that the model may hold at once, by type, those that prove a change of it included. Its CPU and memory are what the charter gives with each GPU. |

### `ModelSource`

Where a model's files are: hf://owner/model:revision, s3://bucket/folder or pvc://claim/folder.

One of: string.

### `Name`

Lowercase letters, digits and inner hyphens, as in a Kubernetes namespace.

One of: string.

### `PassRule`

How many runs must pass, out of how many, such as "4 of 5".

One of: string.

### `Per`

What one actor serves.

One of: `session` or `tenant`.

### `Percent`

A share of the calls, such as 99% or 99.5%.

One of: string.

### `Quantity`

A Kubernetes quantity such as 4, 500m or 8Gi.

One of: string or number.

### `Run`

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `finishWithin` | `Duration` | no | The deadline of one run. |
| `schedule` | `Schedule` | no | A five-field cron schedule. Without one, the workload runs on demand. |

### `Schedule`

A five-field cron schedule, or @hourly, @daily, @weekly, @monthly or @yearly, in UTC.

One of: string.

### `Serve`

How an agent is called and kept running. Without `per`, one actor serves each session. What this release does with an agent: Tenir places an accepted agent and its team's session driver, and a caller that the agent lists reaches it through the door, one actor for each session. Its session driver suspends a session idle for `suspendAfter`, saves one that runs past `saveEvery`, deletes one idle for `sessions.expireAfter`, ends one at its caller's `DELETE …/_tenir/session`, and keeps at most `atOnce` running by suspending the quietest. It suspends the sessions on a worker that is draining, and reverts a session to its last durable save when Agent Substrate reads it crashed, or when its process answered nothing to two requests in a row. Tenir drafts a declared agent from its image, which it copies into the charter's registry by its digest and inspects, and, where the trial needs nothing a person must approve, runs it once before it proposes it: one session of a draft version that serves nobody, at the charter's draft allocation, through the door's candidate route. The trial reads the ready path and times the cold start; an image that does not answer 200 there on port 80, or whose session never comes up within the wakeup probe's time, is not proposed. A start over 8 seconds at its declared CPU is said on the card and proposed all the same, since it may include the image's pull, and the draft proposes `resumeWithin` from a measured start. Once an agent is placed and its callers are let in, its scenarios prove it, each run in a fresh session through the door's candidate route, and the proof times one resume against `resumeWithin`. Tenir does not yet take a placed agent off. A change of a placed agent's `callers`, `resumeWithin`, `answerWithin`, `suspendAfter`, `sessions` or `moveEveryone`, here, of `keep.saveEvery`, of the hosts, repositories and agents it reaches, or of its `atOnce` is no new version: once it is accepted, Tenir places the agent again, and the change holds once the door serves the new placement and the team's session driver has read it. A change of `ready` here, or of its image, its limits, its kept directories or its model is a new version: Tenir places the accepted file beside the version that serves, whole, tries it through its candidate route before it serves anyone, and once it passes gives it to new sessions; the sessions on the version that served stay on it, or move to the new one at their next suspend when it is marked `moveEveryone`, and Tenir drops that version once no session is on it. A change of `per` or `tenantsFrom`, which every version shares, waits whole, the placed callers and reach staying in force. What a caller sees. A request that comes while its session is being suspended waits for the suspend, up to 2 seconds, and is then let in, and the router resumes the session; past that, and while its session is being ended, it gets 503 with `Retry-After: 2`. An end cuts the session's requests in flight. A request still uploading its body after `answerWithin` (5 minutes without it) and 5 seconds is no longer counted in flight, so the session's next suspend can cut it. When the worker a session runs on is going (its pod is being deleted), the session is suspended at its first moment without a request in flight, and 2 minutes after the worker began to go at the latest, which cuts a request still in flight; a request that comes meanwhile waits for that suspend, as for any, and the next one resumes the session on another worker with its kept files. After a change of the leading session driver, a draining worker's sessions are suspended only once the new leader has led for the agent's `answerWithin` and 5 seconds, or at their 2 minutes if that comes first, still before the worker stops. A session that crashed (its sandbox or its worker gone without warning, or a failed resume) gets one error and is then restored to its last durable save: the first request after the crash reads 503 with Agent Substrate's router's words for a crashed session (`… unavailable: … got: ACTOR_STATE_CRASHED …`), the session driver then reads the session and restores it, and the next request gets it as of its last save, its answers carrying `Tenir-Session-Restored` with a time no later than that save, in RFC 3339 UTC, until it is saved again, and work written after that time is gone. With no request, the session driver finds the crash within half a minute and restores it then. The time can be earlier than the true last save, never later. The header belongs to the replica of the session driver that restored the session, so after a change of the leading session driver the session's callers stop reading it before its next save. It is the session driver's alone: the door drops a `Tenir-Session-Restored` that the agent sets on its own answer. A session with no durable save (one that crashed before its first save), and one that crashed again after three restores within ten minutes, is not restored: it is refused 503 with no `Retry-After`, and a retry gets the same answer until its caller ends it. One that crashed again after a restore by a session driver that began to lead less than ten minutes before is restored when that driver has led for ten minutes, or sooner, once its own restore of the session is ten minutes old: until then it is refused 503 with a `Retry-After` of the seconds left. A session whose process exited while its sandbox runs is read running by Agent Substrate, and its router answers each of its requests itself with 503 and Envoy's words, `upstream connect error or disconnect/reset before headers. reset reason: connection termination`. Once two requests of the session in a row, the second sent a second or more after the first one's answer and within a minute of it, got that answer from the router, with no answer of the agent's own between them, the session is restored to its last durable save as after a crash. A request sent within about 2 seconds of the second one still reads the router's 503, since the session driver waits that long for a late word of an answer of the agent's own before it restores; a request after that waits for the restore, finds the session at its last save, and its answers carry `Tenir-Session-Restored`. From the first such 503 until the agent's process answers again, a minute passes or the restore is over, the session gets no save at `saveEvery` and no idle suspend, so that the save it goes back to is one taken before its process stopped answering. So an agent whose process answers nothing to two requests in a row, by exiting or by closing the connection without an answer, is put back to its last save, and what it wrote since is gone; an agent that answers 503 itself is left as it is, whatever its body. Such a session with no durable save, or past the three restores within ten minutes (one, for a session driver that began to lead less than ten minutes before), is left as it is, in its place: each request gets the router's 503 until its caller ends it with `DELETE …/_tenir/session`, and the same name then opens a new session, which starts without the files the old one kept. A request cut by the session driver's own suspend, restore or end, or sent before a session driver that began to lead had led for `answerWithin` and 5 seconds, does not count towards the two. Candidate sessions do not count towards `sessions.max` and have a cap of their own, as many, and each is deleted after 10 minutes without a request, whatever `expireAfter` says. The team's scenario account ends a candidate session it opened with `DELETE …/_candidate/<version>/_tenir/session`, naming it as it opened it: by its `Tenir-Session`, or by its `Tenir-Tenant` where the agent serves per tenant, which ends its own candidate actor and never the serving tenant of that name, which no caller ends. The team's scenario account, `tenir-scenario` in `tenir-runs-<team>`, and no other caller, suspends its own candidate session with `POST …/_candidate/<version>/_tenir/suspend` and its `Tenir-Session` (and `Tenir-Tenant` where the agent serves per tenant): the session driver suspends the session synchronously and answers 204 once its save is in storage, and the session's next request resumes it. A session that does not run is answered in words that say why: 404 when there is no such session (a version the agent's file does not hold is 404 too, told apart by its words, which name the version), 409 when it is suspended already or its end is under way, which says nothing of storage: only a 204 says the save is in storage, and 503 with no `Retry-After` when Agent Substrate reads it crashed. While another suspend of it is under way, or its save goes on past 27 seconds, the answer is 503 with `Retry-After: 2`, and a retry reads 204 or 409. The door waits 30 seconds for the session driver's answer to that call, and 3 seconds for every other. Any other caller, and that call on the serving route, gets 501, as for a call the session driver does not offer. After a change of the leading session driver, an agent that runs `atOnce` sessions refuses to resume a suspended one, 503 with `Retry-After: 5`, for up to `answerWithin` and 5 seconds, since the new leader cannot yet know which running session is quiet; and no session is deleted before the new leader has itself seen it go without a request for `expireAfter`. While no replica of the session driver leads, as during that change, and when the driver answers later than 3 seconds or cannot be reached, the door answers 503 itself, with `Retry-After: 2`, `tenir-door-refusal: no-driver` and a sentence that names the request's id: a retry is right. A session that the driver finds or opens slowly goes on being found or opened after the door gives up, and a retry gets in once it is. An agent whose file the session driver has not read yet, one just placed or one whose file it cannot read after a restart, is refused 503 with `Retry-After: 2`, and 404 means that a read of the team's agents within the last second found no such agent. A door pod that stops, as each release rolls them, tells its callers to move to the other pod and waits for its requests in flight, at least 10 seconds and at most 315: a request that reached it in its first 10 seconds and is answered within its `answerWithin` finishes, and one still in flight at 315 seconds is cut.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `answerWithin` | `Duration` | no | How long one answer may take, at most 5 minutes. |
| `callers` | list of `Caller` | no | Who may call: `team/name` for a Tenir task or agent, or `pod:namespace/account` for a pod's service account. |
| `moveEveryone` | boolean | no | Marks this version "move everyone": each session is to move to it at its next suspend, instead of finishing on the version it started on, once it serves new sessions: the session driver moves the sessions to the version its file marks so. It keeps the same files as the version it replaces. The mark holds for the version it came with and for no later one: a later version that carries it still is refused, and one without it moves nobody. |
| `per` | `Per` | no | `session`: one actor for each caller and `Tenir-Session` value. `tenant`: one actor for each tenant. |
| `ready` | `UrlPath` | no | The path that answers 200 when the agent can take requests. |
| `resumeWithin` | `Duration` | no | How soon a suspended session answers again, at most 8 seconds. A declared agent's draft proposes it from the cold start its trial measured, and the card says when a declared one cannot hold. A proof of a placed agent times one resume of a fresh session against it, and a resume over it leaves the agent unmet. |
| `sessions` | `Sessions` | no | How many sessions may exist, and how long an idle one is kept. |
| `suspendAfter` | `Duration` | no | How long a session goes without a request in flight before it is suspended, synchronously when the agent keeps files. Without it, 10 minutes. The next request resumes it. |
| `tenantsFrom` | list of `Caller` | no | For `per: tenant` only: the callers trusted to name the tenant in `Tenir-Tenant`. Without it, each caller is its own tenant. |

### `ServiceServe`

How a service is called. Each request stands alone, and any copy answers it. Its callers reach it at `http://<name>.tenir-services-<team>.svc`, on port 80.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `answerWithin` | `AnswerTime` | no | How long one answer may take, such as `300ms` or `2s`, at most 5 minutes. A scenario whose answer takes longer fails. An accepted service has one. |
| `callers` | list of `Caller` | no | Who may call: `team/name` for another service, or `namespace:name` for every pod of a namespace, which is none of Tenir's own. |
| `checkEvery` | `Duration` | no | How often the scenarios run against the version that serves: 1, 2, 3, 4, 5, 6, 10, 12, 15, 20 or 30 minutes, or 1, 2, 3, 4, 6, 8, 12 or 24 hours. Without it, 10 minutes. |
| `port` | integer | no | The port that the image listens on, from 1024 to 65535. Without it, 8080. Tenir sets it as `PORT`, so an image that reads `PORT` needs nothing. Callers use port 80 whatever it is. |
| `ready` | `UrlPath` | no | The path that answers 200 when a copy can take requests. An accepted service has one. |

### `Sessions`

How many sessions of an agent may exist, and how long an idle one is kept.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `expireAfter` | `Duration` | no | How long a session that gets no request is kept before it is deleted with its files. Without it, 7 days. A caller that comes back with the same session name gets a new, empty session. |
| `max` | integer | no | The most sessions that may exist, running or suspended. Without it, 100. |

### `Shape`

What a call of a class looks like, in tokens. A token is about four characters of English.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `gap` | `Duration` | no | For a conversation: how long passes between an answer and the next call. |
| `output` | integer | yes | How long the answer is. |
| `prompt` | `Tokens` | yes | How long the prompt is: a number, or a range such as `30000-100000`. |
| `sharedPrefix` | integer | no | How much of the prompt's start every call of the class shares, such as the instructions. Left out when they share none. |
| `turns` | integer | no | For a conversation: how many calls it makes, each with what was said before. |

### `Slo`

What the calls of a class are promised. It has all three.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `goodput` | `Percent` | yes | The share of the calls that must meet both. |
| `tpot` | `Latency` | yes | The longest time for each token after the first. |
| `ttft` | `Latency` | yes | The longest time to the first token of the answer. |

### `Tokens`

How many tokens: a number, or a range such as 30000-100000.

One of: integer or string.

### `TrafficClass`

One class of calls to a model. It has `shape`, and either `slo` or `sheddable: true`.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `shape` | `Shape` | yes | What a call of the class looks like, roughly. Tenir measures the model with calls of this shape. |
| `sheddable` | boolean | no | Promises nothing: the calls are answered when there is room, and refused first when there is none. |
| `slo` | `Slo` | no | What the calls are promised. |

### `UrlPath`

A path on the workload's HTTP server, such as /healthz.

One of: string.

### `Version`

The version of every record file. A change to the shape of a file after the first tagged release comes with a new version and a migration note.

One of: `v1alpha1`.

### `WhileOpen`

One of: `keep-last-version` or `pause`.

### `WorkloadAllocation`

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `atOnce` | integer | yes | How many runs may exist at once: for an agent, how many sessions may run at once, and for a service, how many copies. |
| `cpu` | `Quantity` | yes | CPU for one run, one running session or one copy. |
| `memory` | `Quantity` | yes | Memory for one run, one running session or one copy. |

### `WorkloadKind`

One of: `Workload`.

### `WorkloadReach`

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `agents` | list of `WorkloadRef` | no | Agents this workload may call, as `team/name`. Each of them lists this workload among its callers. A task's runs and an agent's sessions call one at `https://agents.tenir-door.svc/<team>/<name>/`, the door's address on every platform, with an `Authorization` header of any value, in whose place the egress gateway puts a token for the calling run or session. To an agent that serves each session it sends a `Tenir-Session` header that names the session; to an agent that serves each tenant it sends no `Tenir-Session`, which that agent refuses, and is its own tenant, or names one in `Tenir-Tenant` when the agent lists it in `tenantsFrom`. A workload that an agent no longer lists keeps the rule, and its calls are answered 403 in the session driver's words, which name it. A trial run of a task does not call the agents it names, since its gateway holds no rule for the door, so what the trial measures does not include the call. |
| `hosts` | list of `Host` | no |  |
| `model` | `Name` | no | The model credential, by name, out of those the charter gives the team: for a model outside. A model of this platform goes under `models`. |
| `models` | list of `WorkloadRef` | no | Models of this platform that this workload may call, as `team/name`. `model` is something else: the credential of a model outside. Each model lists this workload under its `serve.callers`, and that list decides who may call it: a workload that names one model reaches the door of them all, and any other that lists it answers it too. Name it here all the same, since a workload's proof waits for the models that it names. A task's runs and an agent's sessions call one at `https://workloads.tenir-models.svc/<team>/<name>/v1`, with an `Authorization` header of any value, in whose place the egress gateway puts a token for the calling run or session. A workload that a model no longer lists is answered 403, in words that name it. A trial run does not call the models its workload names, as it calls no agent. |
| `repositories` | list of `GitUrl` | no |  |

### `WorkloadRef`

A workload by team and name, such as growth/release-notes.

One of: string.

### `WorkloadServe`

How a workload is called: as an agent has it, or as a service has it. A model has `callers` alone.

One of: `Serve` or `ServiceServe`.

### `WorkloadShare`

What a workload may use: `cpu`, `memory` and `atOnce` for a task, an agent or a service, and `gpus` for a model.

One of: `WorkloadAllocation` or `ModelAllocation`.

### `WorkloadType`

The kinds of workload: a task runs to its end, an agent serves HTTP until it is retired, a model answers prompts until it is retired, and a service answers HTTP requests until it is retired.

One of: `task` or `agent` or `model` or `service`.

## `workloads/<team>/<name>/scenarios/<scenario>/scenario.yaml`

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `check` | `Check` | no | How a run of a task is judged, the answer to the single request of an agent or a service, or a model's answer. An agent's steps carry a check each. |
| `during` | `During` | no | `proof` keeps the scenario to the proof of a version, before it takes calls. Without it, the scenario also runs every `serve.checkEvery` while the version serves. Only a service's scenario has it. |
| `goal` | string | no | What the agent is asked to achieve. The scenario of a task, an agent or a service must have it. For a service and a model it is a note that nobody sends. |
| `kind` | `ScenarioKind` | yes |  |
| `messages` | list of `Message` | no | The messages that a model's scenario sends, the last one a user's. Its `check` is `output`, on the answer to them. |
| `request` | `Request` | no | The request of a service's scenario, or of an agent's that has one request and no steps. |
| `runs` | integer | no | How many times the scenario runs. Without it, the workload's pass rule gives the number. For a service it is always the pass rule's. |
| `settings` | map of string | no | Environment variables for the run of a task. |
| `steps` | list of `Step` | no | The requests of an agent's scenario, and the suspends between them. Every run is a fresh session, and its steps go to that one session in order. Tenir's proof of a placed agent runs them, through the door's candidate route of the version under proof. |
| `version` | `Version` | yes |  |

### `AnswerCheck`

What an answer must look like.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `body` | string | no | A regular expression that the answer's body must match. Only the first 64 KiB of a body are read. For a service, a match that needs the end of the text, such as one with `$`, does not count at the place where a longer body was cut. |
| `status` | integer | yes | The HTTP status of the answer. |

### `Check`

How a run of the scenario is judged. Exactly one.

One of: object or object or object or object or object.

### `During`

The part of a service's life that a scenario is kept to.

One of: `proof`.

### `Message`

One message of a conversation with a model.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `content` | string | yes |  |
| `role` | `Role` | yes | Who says it. |

### `Method`

One of: `GET` or `POST` or `PUT` or `PATCH` or `DELETE`.

### `Request`

One request to an agent's session or to a service.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `body` | string | no | The request's body. |
| `contentType` | string | no | What type the body is, such as `text/csv`. Without it, a body that is JSON is sent as `application/json`. Only a service's request has it. |
| `method` | `Method` | no | The HTTP method. Without it, `GET`. |
| `path` | `UrlPath` | yes | The path on the server of the agent or the service. |

### `Role`

Who says a message to a model.

One of: `system` or `user` or `assistant`.

### `ScenarioKind`

One of: `Scenario`.

### `Step`

One step of an agent's scenario: a request with the check on its answer, or a suspend. A suspend step suspends the session and resumes it on the next request, which proves that what the agent keeps survives a suspend. Tenir's proof of a placed agent runs them: a suspend step sends the door's suspend call, and passes once the session's save is in storage.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `check` | `Check` | no | The check on the answer to `request`: `answer`. |
| `request` | `Request` | no |  |
| `suspend` | boolean | no | Suspends the session. A step has either `request` or `suspend`. |

### `UrlPath`

A path on the workload's HTTP server, such as /healthz.

One of: string.

### `Version`

The version of every record file. A change to the shape of a file after the first tagged release comes with a new version and a migration note.

One of: `v1alpha1`.

### `WorkloadRef`

A workload by team and name, such as growth/release-notes.

One of: string.

## `decisions/<id>.yaml`

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `about` | `WorkloadRef` | no | The workload it concerns, if any. |
| `answer` | `Answer` | no |  |
| `cause` | string | yes | What the decision is about, as a stable key, so that the same question is opened once. |
| `cluster` | `Name` | yes |  |
| `fallback` | string | yes | What applies while the decision is open. |
| `kind` | `DecisionKind` | yes |  |
| `openedAt` | `Timestamp` | yes |  |
| `options` | list of `DecisionOption` | yes |  |
| `owner` | `Crew` | yes | The one crew that answers. |
| `question` | string | yes |  |
| `version` | `Version` | yes |  |
| `withdrawn` | `Withdrawn` | no | Written by Tenir instead of an answer, once the cause has gone. |

### `Answer`

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `at` | `Timestamp` | yes |  |
| `by` | `Login` | yes |  |
| `option` | `Name` | yes | The id of the chosen option. |

### `Crew`

A crew: ops, or one team of the AI crew.

One of: `ops` or object.

### `DecisionKind`

One of: `Decision`.

### `DecisionOption`

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `cost` | string | yes | What choosing it costs, in the owner's terms. |
| `id` | `Name` | yes |  |
| `summary` | string | yes |  |

### `Login`

A GitHub login, or an app's bot such as tenir[bot].

One of: string.

### `Name`

Lowercase letters, digits and inner hyphens, as in a Kubernetes namespace.

One of: string.

### `Timestamp`

An RFC 3339 time such as 2026-11-20T07:00:03Z.

One of: string.

### `Version`

The version of every record file. A change to the shape of a file after the first tagged release comes with a new version and a migration note.

One of: `v1alpha1`.

### `Withdrawn`

Why Tenir no longer asks: the decision's cause has gone.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `at` | `Timestamp` | yes |  |
| `why` | string | yes | What made the cause go, in a sentence. |

### `WorkloadRef`

A workload by team and name, such as growth/release-notes.

One of: string.

## `changelog/<cluster>/<id>.yaml`

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `approvals` | list of `Approval` | no |  |
| `class` | `ChangeClass` | yes |  |
| `kind` | `ChangelogKind` | yes |  |
| `openedAt` | `Timestamp` | yes |  |
| `outcome` | `Outcome` | no |  |
| `reason` | string | yes | Why Tenir made the change, in the terms of the workloads it serves. |
| `rule` | `Rule` | yes | The charter rule that allowed the change. |
| `steps` | list of `Step` | no | The change's steps in the order they started. A step appears again only as its next try, once its last try failed. |
| `summary` | string | yes |  |
| `undo` | `UndoKind` | yes |  |
| `version` | `Version` | yes |  |
| `workloads` | list of `WorkloadRef` | no | The workloads the change touches. |

### `Approval`

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `at` | `Timestamp` | yes |  |
| `by` | `Login` | yes |  |
| `change` | string | no | The pull request the approval was given on. |

### `Authority`

One of: `alone` or `ask` or `never`.

### `ChangeClass`

What kind of change a change is. Every class but `workload-new-version` has a row in the charter's authority table; a new version of a workload is always the owner's to accept.

One of: `workload-same-version` or `workload-new-version` or `platform-patch` or `platform-upgrade` or `platform-install` or `platform-swap` or `platform-remove` or `reach` or `allocation` or `team` or `model-climb` or `model-expose`.

### `ChangelogKind`

One of: `ChangelogEntry`.

### `CheckRecord`

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `at` | `Timestamp` | yes |  |
| `evidence` | string | yes | What the check saw, filtered for secrets and cut to size. |
| `name` | string | yes |  |
| `result` | `CheckResult` | yes |  |

### `CheckResult`

One of: `passed` or `failed` or `unknown`.

### `Login`

A GitHub login, or an app's bot such as tenir[bot].

One of: string.

### `Name`

Lowercase letters, digits and inner hyphens, as in a Kubernetes namespace.

One of: string.

### `Outcome`

One of: `done` or `undone` or `declined` or `failed`.

### `Rule`

A rule of the charter, by its field, and what it said at the base of the change.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `authority` | `Authority` | yes |  |
| `field` | string | yes | The charter field, such as `authority.platform-install`. |

### `Step`

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `change` | string | no | The pull request that carried the step, such as `acme/record#12`. |
| `checks` | list of `CheckRecord` | no |  |
| `finishedAt` | `Timestamp` | no |  |
| `id` | `Name` | yes |  |
| `result` | `StepResult` | no |  |
| `revision` | string | no | The commit the step merged as. |
| `startedAt` | `Timestamp` | yes |  |
| `summary` | string | yes |  |

### `StepResult`

One of: `passed` or `failed` or `undone` or `declined`.

### `Timestamp`

An RFC 3339 time such as 2026-11-20T07:00:03Z.

One of: string.

### `UndoKind`

How a change is undone, and so who may let Tenir make it alone.

One of: `revert` or `restore` or `none`.

### `Version`

The version of every record file. A change to the shape of a file after the first tagged release comes with a new version and a migration note.

One of: `v1alpha1`.

### `WorkloadRef`

A workload by team and name, such as growth/release-notes.

One of: string.

## `platform/<cluster>/platform.yaml`

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `agents` | list of `PlacedAgent` | no | The agents whose files and whose team's session driver are on the platform, each as it was last accepted. An agent is not wrapped and has no run: Agent Substrate runs its image as it was accepted, one copy for each session. |
| `build` | `Build` | no | Set while the first build of an empty cluster is under way, from the pull request that opens it to the one that ends it, done or undone. Its components are in the build's order, and none carries `change`. |
| `cluster` | `Name` | yes |  |
| `components` | list of `Component` | no |  |
| `formerCallers` | list of `FormerCaller` | no | The pods that could call a model and may no more, so that they read at the door that they may not and whom to ask, instead of nothing. Tenir writes a note as it drops a caller. It stays for 30 days, and goes with Tenir's next change of a model after that. |
| `kind` | `PlatformKind` | yes |  |
| `models` | list of `PlacedModel` | no | The models on the platform, each with the versions that run. |
| `release` | string | yes | The Tenir release whose packs the platform follows. |
| `retiredModels` | list of `RetiredModel` | no | The models that left the platform, so that their callers read at the door that they are gone, instead of nothing. Tenir writes a note as it takes a model off. It stays for 30 days, and goes with Tenir's next change of a model after that. |
| `services` | list of `PlacedService` | no | The services on the platform, each with the versions that run. |
| `version` | `Version` | yes |  |
| `workloads` | list of `Placed` | no | The workloads whose objects are on the platform, each as it was last accepted: a change to a workload file reaches the cluster only when Tenir materialises it here. |

### `AgentVersion`

One live version of a placed agent that new sessions no longer get: everything of it that reaches its actor template, with its name.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `cpu` | `Quantity` | yes | CPU limit of one running session. |
| `files` | list of `KeptDir` | no | The directories a session keeps. |
| `image` | `ImageRef` | yes | The owner's image, pinned by digest. |
| `memory` | `Quantity` | yes | Memory limit of one running session. |
| `model` | `Name` | no | The model credential the version reaches, by name: its template sets the credential's variable, and the agent's egress keeps the credential's host while the version is live. |
| `name` | `Name` | yes | The version's name, which the agent's file and its candidate route carry. |
| `ready` | `UrlPath` | no | The path that answers 200 when the agent can take requests. |
| `template` | string | no | The name of the actor template the version served with, recorded when it stopped serving new sessions. A charter change, such as the variable of the model's credential, can render the same fields as another template; the sessions on the version stay on this one. So Tenir looks for actors on this name before it drops the version, and serves new sessions with the version again only while its fields still render this name. |

### `AnswerCheck`

What an answer must look like.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `body` | string | no | A regular expression that the answer's body must match. Only the first 64 KiB of a body are read. For a service, a match that needs the end of the text, such as one with `$`, does not count at the place where a longer body was cut. |
| `status` | integer | yes | The HTTP status of the answer. |

### `AnswerTime`

How long one answer may take, such as 300ms, 2s or 1m30s.

One of: string.

### `Build`

The first build of an empty cluster, under way: every install step of every component in one change, judged once and checked step by step after it merges.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `entry` | `Id` | yes | The build's changelog entry, which holds all its steps. |
| `from` | string | yes | The record's revision when the build opened, as a full commit id. An undo takes out every component that the platform there does not hold, so it never changes while the build is under way. |

### `Caller`

A caller: team/name for a Tenir workload. For an agent or a model, also pod:namespace/account for a pod's service account. For a service, also namespace:name for every pod of a namespace.

One of: string.

### `Check`

How a run of the scenario is judged. Exactly one.

One of: object or object or object or object or object.

### `Component`

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `change` | `InChange` | no | Set while a change moves the component. |
| `name` | `Name` | yes |  |
| `pack` | `Name` | yes | The pack that knows how to install, check, upgrade and remove it. |
| `parameters` | map of `Parameter` | no |  |
| `pin` | `PinNote` | no | The charter's pin that holds the component, when one does. |
| `reason` | string | yes | Why the component is there. |
| `version` | string | yes | The component's version or commit, as the pack pins it. |
| `workloads` | list of `WorkloadRef` | no | The workloads that need it. |

### `Date`

A date written as YYYY-MM-DD.

One of: string.

### `Duration`

A length of time such as 90s, 10m, 72h or 1h30m.

One of: string.

### `During`

The part of a service's life that a scenario is kept to.

One of: `proof`.

### `FormerCaller`

A pod that could call a model and may no more: its team took it off the model's callers, or the model was retired and its name was placed again with others. The door lets its namespace in, to tell it so. Nobody can call a model by it.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `caller` | `Caller` | yes | Who could call it. |
| `dropped` | `Date` | yes | The day Tenir made the change that dropped it, or that retired the model it could call, in UTC. Once that is more than 30 days ago, the note goes with Tenir's next change of a model. |
| `name` | `Name` | yes | The model's name in the team's folder. |
| `team` | `Name` | yes | The team that owns the model. |

### `GitUrl`

An https:// Git address with no credentials in it.

One of: string.

### `Host`

A host name such as api.github.com.

One of: string.

### `Id`

Lowercase letters, digits and inner hyphens, up to 128 characters.

One of: string.

### `ImageRef`

A container image, pinned by digest once accepted: registry/repository@sha256:…

One of: string.

### `InChange`

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `entry` | `Id` | yes | The changelog entry of the change. |
| `from` | string | no | The record's revision when the change began. An undo that reverts the whole change brings the cluster's tree back to it, as it was committed there, since a release renders only its own versions. |
| `paused` | boolean | no | While true, the workloads' schedules are paused: the step that pauses runs sets it, and the change's end or its undo clears it. |
| `phase` | `Phase` | yes |  |
| `rerun` | boolean | no | While true, the step under way runs again: the tree leaves out the step's Jobs, so that the GitOps engine deletes the ones that ran, and the commit that clears it brings them back to run anew. A Job whose manifest stays the same never runs again. Ops' answer `retry` to a failed step sets it. |
| `step` | `Name` | yes | The step of the change that is under way: the steps before it are done. |
| `switched` | boolean | no | Whether the workloads' templates run the wrapped images: from the step that switches them, until the change ends and they become the placements' own, or its undo drops them. |
| `target` | string | no | The version an upgrade moves the component to. An install or a removal has none. |
| `wrapped` | map of `ImageRef` | no | The workloads' images wrapped with the runner the change moves to, by `<team>/<name>`. |

### `Keep`

What each session of an agent keeps.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `files` | list of `KeptDir` | no | The directories that are to survive a suspend, a new version, a replaced worker and a Substrate upgrade. Nothing else is to. They survive a suspend and the resume after it, and a worker's end: the session is suspended before its worker goes, and resumes on another with them. A session that crashes goes back to them as of its last save. |
| `saveEvery` | `Duration` | no | How often a session that never goes idle is saved: a suspend that waits until its files are in storage, at the session's first moment with no request in flight once it has run this long. Without it, 1 hour. |

### `KeptDir`

An absolute directory that a session keeps, such as /data.

One of: string.

### `KvCache`

How the prompts already read are stored on the GPU.

One of: `fp8`.

### `Latency`

A short time such as 50ms, 1s or 1.5s.

One of: string.

### `Method`

One of: `GET` or `POST` or `PUT` or `PATCH` or `DELETE`.

### `ModelGpu`

The GPUs of one copy of a model.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `count` | integer | yes | How many of them one copy has. |
| `type` | `Name` | yes | The type, by its name in the charter's `gpus`. |

### `ModelPhase`

Where a version of a model is in its life.

One of: `fetching` or `proving` or `serving` or `leaving`.

### `ModelScaling`

By what the copies of a model follow its callers. The most that run are the `replicas` of the version that serves.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `callsPerCopy` | integer | yes | With how many calls at a time on each copy one more copy comes: 80% of what one was measured to hold in the proof that let the callers in. |
| `least` | integer | yes | How many copies run at least. |

### `ModelSource`

Where a model's files are: hf://owner/model:revision, s3://bucket/folder or pvc://claim/folder.

One of: string.

### `ModelVersion`

One way of running a model.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `classes` | array | no | The classes that this version is held to, where they are others than the model's. Those of a new version become the model's once it answers every call, and the older one keeps its own until it is gone. |
| `cpuTier` | `Quantity` | no | The memory outside the GPU that keeps prompts already read, for each copy. Left out when there is none. |
| `gpu` | `ModelGpu` | yes | The GPUs of one copy. |
| `id` | string | yes | Eight characters computed from the version's settings, which are every field but `classes`, `replicas`, `weight` and `phase`. Tenir writes it. |
| `kvCache` | `KvCache` | no | How the prompts already read are stored on the GPU. Left out when it is the engine's own choice. |
| `maxModelLen` | integer | yes | The longest prompt and answer together, in tokens. |
| `mtp` | integer | no | How many tokens the model guesses ahead at each step. Left out when it guesses none. |
| `phase` | `ModelPhase` | yes | Where the version is in its life. |
| `replicas` | integer | yes | How many copies run: the most that may, where they follow the model's callers (`scaling`). |
| `router` | `Router` | yes | How a prompt finds the copy that answers it. |
| `source` | `ModelSource` | yes | Where the model's files are. A source on Hugging Face names one commit, so its files never change. |
| `weight` | integer | yes | Out of 100 calls to the model, how many this version answers. |

### `Name`

Lowercase letters, digits and inner hyphens, as in a Kubernetes namespace.

One of: string.

### `Parameter`

A parameter's value: text, a whole number, a flag, or a map of text by name, for a parameter that the pack takes as a map, such as settings passed on from the charter.

One of: boolean or integer or string or map of string.

### `PassRule`

How many runs must pass, out of how many, such as "4 of 5".

One of: string.

### `Per`

What one actor serves.

One of: `session` or `tenant`.

### `Percent`

A share of the calls, such as 99% or 99.5%.

One of: string.

### `Phase`

Which of its pack's steps a change goes through.

One of: `install` or `upgrade` or `remove`.

### `PinNote`

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `until` | `Date` | no |  |
| `version` | string | yes |  |

### `Placed`

A workload as it was materialised. Its objects under `system/`, `apps/` and `ax/` are rendered from this entry and the charter.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `allocation` | `WorkloadAllocation` | yes |  |
| `command` | list of string | yes | The command the task runs: the workload's own, or else the image's entrypoint followed by its command. |
| `finishWithin` | `Duration` | yes |  |
| `image` | `ImageRef` | yes | The wrapped image, in the charter's registry, pinned by digest. |
| `next` | `Placed` | no | The accepted new version, proven beside this one. Nothing renders from it: this one keeps running until its scenarios pass, or its team decides to switch anyway. |
| `original` | `ImageRef` | yes | The owner's image it was made from, pinned by digest. |
| `paused` | boolean | no | While true, its schedule is suspended and Tenir starts none of its runs: its crew answered a decision about it with `pause`, or one is open and its `whileOpen` is `pause`. A new version is placed without it. |
| `placedAt` | `Timestamp` | no | When Tenir placed it: a draft's period runs from here. |
| `reach` | `WorkloadReach` | no |  |
| `schedule` | `Schedule` | no | Without a schedule, the workload runs on demand only. |
| `workload` | `WorkloadRef` | yes |  |

### `PlacedAgent`

An agent as it was placed: everything of its accepted file that renders. Its file, in a ConfigMap under `apps/`, the door's route to it, and its team's session driver under `system/` are rendered from this entry and the charter, never from the workload's file as it stands. So an owner's later change to the file waits in the record until Tenir places the agent again: a change that is no new version, such as its callers, the hosts it reaches or its `atOnce`, as soon as it is accepted; a new version ([`PlacedAgent::new_version`]) beside the one that serves, as [`PlacedAgent::next`], until its trial passes and, when the agent has scenarios, they prove it; its retirement or its removal once retiring is built.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `allocation` | `WorkloadAllocation` | yes | What one session may use, and how many run at once, as it was accepted. |
| `earlier` | list of `AgentVersion` | no | The agent's earlier versions that are still live: each served new sessions once, and sessions may still be on it. Their templates stay in the agent's file until Tenir drops a version, once Agent Substrate holds no actor on its template; new sessions never get one. |
| `image` | `ImageRef` | yes | The owner's image, pinned by digest, as it was accepted. Agent Substrate runs it as it is. |
| `keep` | `Keep` | no | What each session keeps, as it was accepted. |
| `next` | `PlacedAgent` | no | An accepted new version placed beside this one, as its entry: the accepted file at its accepted size, with its own name in `version`. It serves nobody: the keeper tries it through its candidate route, as an agent is tried before it first serves, proves it with the agent's scenarios when it has any, and once its trial passes and its scenarios, if any, kept it, Tenir makes it the version new sessions get, by a change of its own that moves this entry's version among the earlier ones and nothing else. A refused one stays beside, serving nobody, until an accepted change is placed over it. |
| `placedAt` | `Timestamp` | no | When Tenir placed it. |
| `reach` | `WorkloadReach` | no | What its sessions reach, as it was accepted. |
| `serve` | `Serve` | yes | How it is called, as it was accepted: who may call, per session or per tenant, the ready path, the times and the session limits. |
| `trial` | integer | no | Set on a trial's entry: the number of the declaration's pull request whose draft this entry runs once, before it is proposed. Such an entry is no accepted agent. It renders as one with a single difference: its file lists the team's trial account alone as its caller ([`crate::agent::TRIAL_ACCOUNT`]), which the session driver admits on a candidate route of a file that names it and on no serving route, so that nothing reaches the draft version but its candidate route, and the trial reaches no other agent. No person approves it, so its entry names no caller and no model, runs one session at the charter's draft allocation, reaches only hosts the charter already lets the team reach, and is placed only for a team with an agent placed. Its image is the one Tenir staged in the charter's registry, pinned by its digest: on a cluster whose charter names no registry, no trial is placed. While it is tried, the declaration is a pull request of its own, and the record holds no file of the agent; a file of the same name that the record holds must be the declared agent's, and the entry's image is that file's image as Tenir stages it. Tenir takes it off as soon as the trial's result is read. |
| `trying` | boolean | no | Set on an accepted agent's entry from its first placement until its trial passes: the agent is being tried, and serves no caller yet. Such an entry is the accepted file, at its accepted size, with its accepted reach and model, and renders as such with a single difference: its file lists the team's trial account alone as its caller, as a trial's entry's does, so that the session driver refuses every other caller on every route, and the keeper's trial reaches it on its candidate route alone. Once the trial passes, Tenir lets the callers in by a change that takes this off and nothing else. Until then an accepted change of the agent, a new image included, is placed over the entry and tried again, since no caller was ever served, and an agent whose file is taken away comes off at once. An entry placed before this field existed has none, and serves as it did. |
| `version` | `Name` | no | The name of the version this entry's form is, the one new sessions get, when it is not the name its image gives ([`image_version_name`]): set on a version that was placed beside another, whose name was chosen then. Absent on an agent's first version, whose name its image gives, as it always did. |
| `workload` | `WorkloadRef` | yes |  |

### `PlacedClass`

A class of a placed model, with either `slo` or `sheddable: true`.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `name` | `Name` | yes | The name that a call gives in its `Tenir-Class` header. |
| `sheddable` | boolean | no | Promises nothing: the calls are refused first when there is no room. |
| `slo` | `Slo` | no | What the calls are promised. |

### `PlacedModel`

A model on the platform: what its accepted file says of its callers and of what they are promised, and the versions that run. What the file says belongs to the model and to no version of it, so a new caller or another SLO starts nothing again.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `callers` | list of `Caller` | yes | Who may call it, as it was accepted. |
| `classes` | list of `PlacedClass` | yes | The classes of its calls and what each is promised, as they were accepted, in the order of their priority. |
| `name` | `Name` | yes | The model's name in the team's folder. |
| `scaling` | `ModelScaling` | no | By what the copies of the version that serves follow the model's callers, between a least number and its `replicas`. Left out while their number is fixed: the GPUs leave no room for more, its proof did not measure what a copy holds, or the callers move to another version. Tenir writes it. |
| `servedName` | `Name` | yes | The name that callers send as `model`, as it was accepted. |
| `stopped` | boolean | no | Whether the server that was being started is taken down again: it did not come up, or its proof did not let its callers in. Its team is asked what to do, or ops where Tenir could not measure it, in a decision about this version. The version holds no GPU meanwhile, and its files stay in their volume. Left out while the server may run. Only a model that answers no caller can be stopped. Tenir writes it. |
| `team` | `Name` | yes | The team that owns the model. |
| `versions` | list of `ModelVersion` | yes | The versions that run, in the order they came: one, or two while one is tried beside the other or takes over from it. |
| `volumeSize` | `Quantity` | no | The size of the volume that Tenir fetches the model's files into, as the charter's GPUs gave it when the model came. A volume never gets smaller, so it stays whatever becomes of the charter, and a version that comes may raise it. Left out when Tenir fetches no file of the model: the charter names no `checkpoints.storageClass`, or the files are in a volume already. Tenir writes it. |

### `PlacedScenario`

A scenario of a service on the platform: all of its file that a round is judged by. Its goal stays in the file, since nothing on the cluster reads it.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `check` | `Check` | yes | The check on the answer: `answer`. |
| `during` | `During` | no | `proof` when it runs only in the proof of a version. |
| `request` | `Request` | yes |  |

### `PlacedService`

A service on the platform: who may call it and how many copies it may have, as its accepted file says, and the versions that run. The size of a copy, the hosts it may call and what it is judged by are each version's own, so that a second one brings its own while the first keeps what it has. They follow the file too, in the version whose id the file still has: none of them makes another version.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `atOnce` | integer | yes | The most copies at once, as it was accepted. |
| `callers` | list of `Caller` | yes | Who may call it, as it was accepted. |
| `checkEvery` | `Duration` | no | How often the scenarios run against the version that serves, as it was accepted. Left out when the file has none, and then 10 minutes. |
| `leaving` | boolean | no | Whether the service was retired and its copies are gone: it has no version, and only its network policies are left, for the copies that end their last answers. Left out until then. Tenir writes it. |
| `placedAt` | `Timestamp` | yes | When Tenir placed it. |
| `scaling` | `Scaling` | no | `fixed` where nothing on the cluster scales the copies. Left out where the cluster does. Tenir writes it. |
| `versions` | list of `ServiceVersion` | no | The versions that run, in the order they came: one, or two while a second is on its way in, or while one is held or leaves. |
| `workload` | `WorkloadRef` | yes |  |

### `PlatformKind`

One of: `Platform`.

### `Quantity`

A Kubernetes quantity such as 4, 500m or 8Gi.

One of: string or number.

### `Request`

One request to an agent's session or to a service.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `body` | string | no | The request's body. |
| `contentType` | string | no | What type the body is, such as `text/csv`. Without it, a body that is JSON is sent as `application/json`. Only a service's request has it. |
| `method` | `Method` | no | The HTTP method. Without it, `GET`. |
| `path` | `UrlPath` | yes | The path on the server of the agent or the service. |

### `RetiredModel`

What is left of a model that Tenir took off the platform: enough for the door to tell its callers so. It holds nothing on the cluster, and nobody can call a model by it.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `callers` | list of `Caller` | yes | Who could call it when it left. |
| `name` | `Name` | yes | The model's name in the team's folder, as it was. |
| `retired` | `Date` | yes | The day Tenir made the change that took it off, in UTC. Once that is more than 30 days ago, the note goes with Tenir's next change of a model. |
| `team` | `Name` | yes | The team that owned the model. |

### `Router`

How a prompt finds the copy of the model that answers it.

One of: `blind` or `cacheAware` or `precise`.

### `Scaling`

How the number of copies of a service is kept.

One of: `fixed`.

### `Schedule`

A five-field cron schedule, or @hourly, @daily, @weekly, @monthly or @yearly, in UTC.

One of: string.

### `Serve`

How an agent is called and kept running. Without `per`, one actor serves each session. What this release does with an agent: Tenir places an accepted agent and its team's session driver, and a caller that the agent lists reaches it through the door, one actor for each session. Its session driver suspends a session idle for `suspendAfter`, saves one that runs past `saveEvery`, deletes one idle for `sessions.expireAfter`, ends one at its caller's `DELETE …/_tenir/session`, and keeps at most `atOnce` running by suspending the quietest. It suspends the sessions on a worker that is draining, and reverts a session to its last durable save when Agent Substrate reads it crashed, or when its process answered nothing to two requests in a row. Tenir drafts a declared agent from its image, which it copies into the charter's registry by its digest and inspects, and, where the trial needs nothing a person must approve, runs it once before it proposes it: one session of a draft version that serves nobody, at the charter's draft allocation, through the door's candidate route. The trial reads the ready path and times the cold start; an image that does not answer 200 there on port 80, or whose session never comes up within the wakeup probe's time, is not proposed. A start over 8 seconds at its declared CPU is said on the card and proposed all the same, since it may include the image's pull, and the draft proposes `resumeWithin` from a measured start. Once an agent is placed and its callers are let in, its scenarios prove it, each run in a fresh session through the door's candidate route, and the proof times one resume against `resumeWithin`. Tenir does not yet take a placed agent off. A change of a placed agent's `callers`, `resumeWithin`, `answerWithin`, `suspendAfter`, `sessions` or `moveEveryone`, here, of `keep.saveEvery`, of the hosts, repositories and agents it reaches, or of its `atOnce` is no new version: once it is accepted, Tenir places the agent again, and the change holds once the door serves the new placement and the team's session driver has read it. A change of `ready` here, or of its image, its limits, its kept directories or its model is a new version: Tenir places the accepted file beside the version that serves, whole, tries it through its candidate route before it serves anyone, and once it passes gives it to new sessions; the sessions on the version that served stay on it, or move to the new one at their next suspend when it is marked `moveEveryone`, and Tenir drops that version once no session is on it. A change of `per` or `tenantsFrom`, which every version shares, waits whole, the placed callers and reach staying in force. What a caller sees. A request that comes while its session is being suspended waits for the suspend, up to 2 seconds, and is then let in, and the router resumes the session; past that, and while its session is being ended, it gets 503 with `Retry-After: 2`. An end cuts the session's requests in flight. A request still uploading its body after `answerWithin` (5 minutes without it) and 5 seconds is no longer counted in flight, so the session's next suspend can cut it. When the worker a session runs on is going (its pod is being deleted), the session is suspended at its first moment without a request in flight, and 2 minutes after the worker began to go at the latest, which cuts a request still in flight; a request that comes meanwhile waits for that suspend, as for any, and the next one resumes the session on another worker with its kept files. After a change of the leading session driver, a draining worker's sessions are suspended only once the new leader has led for the agent's `answerWithin` and 5 seconds, or at their 2 minutes if that comes first, still before the worker stops. A session that crashed (its sandbox or its worker gone without warning, or a failed resume) gets one error and is then restored to its last durable save: the first request after the crash reads 503 with Agent Substrate's router's words for a crashed session (`… unavailable: … got: ACTOR_STATE_CRASHED …`), the session driver then reads the session and restores it, and the next request gets it as of its last save, its answers carrying `Tenir-Session-Restored` with a time no later than that save, in RFC 3339 UTC, until it is saved again, and work written after that time is gone. With no request, the session driver finds the crash within half a minute and restores it then. The time can be earlier than the true last save, never later. The header belongs to the replica of the session driver that restored the session, so after a change of the leading session driver the session's callers stop reading it before its next save. It is the session driver's alone: the door drops a `Tenir-Session-Restored` that the agent sets on its own answer. A session with no durable save (one that crashed before its first save), and one that crashed again after three restores within ten minutes, is not restored: it is refused 503 with no `Retry-After`, and a retry gets the same answer until its caller ends it. One that crashed again after a restore by a session driver that began to lead less than ten minutes before is restored when that driver has led for ten minutes, or sooner, once its own restore of the session is ten minutes old: until then it is refused 503 with a `Retry-After` of the seconds left. A session whose process exited while its sandbox runs is read running by Agent Substrate, and its router answers each of its requests itself with 503 and Envoy's words, `upstream connect error or disconnect/reset before headers. reset reason: connection termination`. Once two requests of the session in a row, the second sent a second or more after the first one's answer and within a minute of it, got that answer from the router, with no answer of the agent's own between them, the session is restored to its last durable save as after a crash. A request sent within about 2 seconds of the second one still reads the router's 503, since the session driver waits that long for a late word of an answer of the agent's own before it restores; a request after that waits for the restore, finds the session at its last save, and its answers carry `Tenir-Session-Restored`. From the first such 503 until the agent's process answers again, a minute passes or the restore is over, the session gets no save at `saveEvery` and no idle suspend, so that the save it goes back to is one taken before its process stopped answering. So an agent whose process answers nothing to two requests in a row, by exiting or by closing the connection without an answer, is put back to its last save, and what it wrote since is gone; an agent that answers 503 itself is left as it is, whatever its body. Such a session with no durable save, or past the three restores within ten minutes (one, for a session driver that began to lead less than ten minutes before), is left as it is, in its place: each request gets the router's 503 until its caller ends it with `DELETE …/_tenir/session`, and the same name then opens a new session, which starts without the files the old one kept. A request cut by the session driver's own suspend, restore or end, or sent before a session driver that began to lead had led for `answerWithin` and 5 seconds, does not count towards the two. Candidate sessions do not count towards `sessions.max` and have a cap of their own, as many, and each is deleted after 10 minutes without a request, whatever `expireAfter` says. The team's scenario account ends a candidate session it opened with `DELETE …/_candidate/<version>/_tenir/session`, naming it as it opened it: by its `Tenir-Session`, or by its `Tenir-Tenant` where the agent serves per tenant, which ends its own candidate actor and never the serving tenant of that name, which no caller ends. The team's scenario account, `tenir-scenario` in `tenir-runs-<team>`, and no other caller, suspends its own candidate session with `POST …/_candidate/<version>/_tenir/suspend` and its `Tenir-Session` (and `Tenir-Tenant` where the agent serves per tenant): the session driver suspends the session synchronously and answers 204 once its save is in storage, and the session's next request resumes it. A session that does not run is answered in words that say why: 404 when there is no such session (a version the agent's file does not hold is 404 too, told apart by its words, which name the version), 409 when it is suspended already or its end is under way, which says nothing of storage: only a 204 says the save is in storage, and 503 with no `Retry-After` when Agent Substrate reads it crashed. While another suspend of it is under way, or its save goes on past 27 seconds, the answer is 503 with `Retry-After: 2`, and a retry reads 204 or 409. The door waits 30 seconds for the session driver's answer to that call, and 3 seconds for every other. Any other caller, and that call on the serving route, gets 501, as for a call the session driver does not offer. After a change of the leading session driver, an agent that runs `atOnce` sessions refuses to resume a suspended one, 503 with `Retry-After: 5`, for up to `answerWithin` and 5 seconds, since the new leader cannot yet know which running session is quiet; and no session is deleted before the new leader has itself seen it go without a request for `expireAfter`. While no replica of the session driver leads, as during that change, and when the driver answers later than 3 seconds or cannot be reached, the door answers 503 itself, with `Retry-After: 2`, `tenir-door-refusal: no-driver` and a sentence that names the request's id: a retry is right. A session that the driver finds or opens slowly goes on being found or opened after the door gives up, and a retry gets in once it is. An agent whose file the session driver has not read yet, one just placed or one whose file it cannot read after a restart, is refused 503 with `Retry-After: 2`, and 404 means that a read of the team's agents within the last second found no such agent. A door pod that stops, as each release rolls them, tells its callers to move to the other pod and waits for its requests in flight, at least 10 seconds and at most 315: a request that reached it in its first 10 seconds and is answered within its `answerWithin` finishes, and one still in flight at 315 seconds is cut.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `answerWithin` | `Duration` | no | How long one answer may take, at most 5 minutes. |
| `callers` | list of `Caller` | no | Who may call: `team/name` for a Tenir task or agent, or `pod:namespace/account` for a pod's service account. |
| `moveEveryone` | boolean | no | Marks this version "move everyone": each session is to move to it at its next suspend, instead of finishing on the version it started on, once it serves new sessions: the session driver moves the sessions to the version its file marks so. It keeps the same files as the version it replaces. The mark holds for the version it came with and for no later one: a later version that carries it still is refused, and one without it moves nobody. |
| `per` | `Per` | no | `session`: one actor for each caller and `Tenir-Session` value. `tenant`: one actor for each tenant. |
| `ready` | `UrlPath` | no | The path that answers 200 when the agent can take requests. |
| `resumeWithin` | `Duration` | no | How soon a suspended session answers again, at most 8 seconds. A declared agent's draft proposes it from the cold start its trial measured, and the card says when a declared one cannot hold. A proof of a placed agent times one resume of a fresh session against it, and a resume over it leaves the agent unmet. |
| `sessions` | `Sessions` | no | How many sessions may exist, and how long an idle one is kept. |
| `suspendAfter` | `Duration` | no | How long a session goes without a request in flight before it is suspended, synchronously when the agent keeps files. Without it, 10 minutes. The next request resumes it. |
| `tenantsFrom` | list of `Caller` | no | For `per: tenant` only: the callers trusted to name the tenant in `Tenir-Tenant`. Without it, each caller is its own tenant. |

### `ServiceCredential`

A credential that a copy of a service reads from its environment.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `env` | string | yes | The variable that holds it. |
| `key` | string | yes | The Secret's key that holds the value. |
| `name` | `Name` | yes | The credential's name in the charter, which is the name of its Secret. |

### `ServicePhase`

Where a version of a service is in its life. A first version goes from `proving` to `serving`. A second one goes from `proving` to `raised` to `serving`, and the change that lets it serve makes the other `held`. When Tenir goes back, the one that is held serves again, and the other is `leaving`.

One of: `proving` or `raised` or `serving` or `held` or `leaving`.

### `ServicePromise`

What the rounds of a version are judged by: what the file said when the version came, or says since, if the file still asks for this version.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `answerWithin` | `AnswerTime` | yes | How long one answer may take. |
| `pass` | `PassRule` | no | How many of the last rounds of each scenario must pass. Left out when the file has none, as a draft's may. |
| `scenarios` | object | no | What each scenario sends and how its answer is judged. |

### `ServiceVersion`

One way of running a service: everything that a copy runs by, what it is judged by, how large it is, and how many there are.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `anyway` | boolean | no | Whether the team said to use the version although it failed its scenarios. Left out otherwise. |
| `architectures` | list of string | no | The architectures of the nodes that its copies run on, such as `amd64`. Left out when the image has one for every node of the cluster. Tenir writes it. |
| `atLeast` | integer | yes | The fewest copies that run. |
| `atMost` | integer | yes | The most copies that run, at most the service's `atOnce`. |
| `cpu` | `Quantity` | yes | The CPU of one copy. |
| `credentials` | list of `ServiceCredential` | no | The credentials that a copy gets, as the charter gave them when the version came. |
| `hosts` | list of `Host` | no | The hosts it may call, as they were accepted. |
| `id` | string | yes | Eight characters computed from what a copy runs by: `image`, `port`, `ready`, `settings` and `credentials`. Tenir writes it. |
| `image` | `ImageRef` | yes | The image, pinned by digest, as it was accepted. |
| `memory` | `Quantity` | yes | The memory of one copy. |
| `phase` | `ServicePhase` | yes | Where the version is in its life. |
| `port` | integer | yes | The port the image listens on. |
| `promise` | `ServicePromise` | yes | What its rounds are judged by. |
| `ready` | `UrlPath` | yes | The path that answers 200 when a copy can take requests. |
| `restart` | integer | no | How many times Tenir restarted the copies. Left out until it does. |
| `settings` | map of string | no | The environment variables that the file sets. |
| `stopped` | boolean | no | Whether Tenir took the copies down, so that a version that cannot run holds nothing while its team is asked what to do. Left out while the version may run. |

### `Sessions`

How many sessions of an agent may exist, and how long an idle one is kept.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `expireAfter` | `Duration` | no | How long a session that gets no request is kept before it is deleted with its files. Without it, 7 days. A caller that comes back with the same session name gets a new, empty session. |
| `max` | integer | no | The most sessions that may exist, running or suspended. Without it, 100. |

### `Slo`

What the calls of a class are promised. It has all three.

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `goodput` | `Percent` | yes | The share of the calls that must meet both. |
| `tpot` | `Latency` | yes | The longest time for each token after the first. |
| `ttft` | `Latency` | yes | The longest time to the first token of the answer. |

### `Timestamp`

An RFC 3339 time such as 2026-11-20T07:00:03Z.

One of: string.

### `UrlPath`

A path on the workload's HTTP server, such as /healthz.

One of: string.

### `Version`

The version of every record file. A change to the shape of a file after the first tagged release comes with a new version and a migration note.

One of: `v1alpha1`.

### `WorkloadAllocation`

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `atOnce` | integer | yes | How many runs may exist at once: for an agent, how many sessions may run at once, and for a service, how many copies. |
| `cpu` | `Quantity` | yes | CPU for one run, one running session or one copy. |
| `memory` | `Quantity` | yes | Memory for one run, one running session or one copy. |

### `WorkloadReach`

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `agents` | list of `WorkloadRef` | no | Agents this workload may call, as `team/name`. Each of them lists this workload among its callers. A task's runs and an agent's sessions call one at `https://agents.tenir-door.svc/<team>/<name>/`, the door's address on every platform, with an `Authorization` header of any value, in whose place the egress gateway puts a token for the calling run or session. To an agent that serves each session it sends a `Tenir-Session` header that names the session; to an agent that serves each tenant it sends no `Tenir-Session`, which that agent refuses, and is its own tenant, or names one in `Tenir-Tenant` when the agent lists it in `tenantsFrom`. A workload that an agent no longer lists keeps the rule, and its calls are answered 403 in the session driver's words, which name it. A trial run of a task does not call the agents it names, since its gateway holds no rule for the door, so what the trial measures does not include the call. |
| `hosts` | list of `Host` | no |  |
| `model` | `Name` | no | The model credential, by name, out of those the charter gives the team: for a model outside. A model of this platform goes under `models`. |
| `models` | list of `WorkloadRef` | no | Models of this platform that this workload may call, as `team/name`. `model` is something else: the credential of a model outside. Each model lists this workload under its `serve.callers`, and that list decides who may call it: a workload that names one model reaches the door of them all, and any other that lists it answers it too. Name it here all the same, since a workload's proof waits for the models that it names. A task's runs and an agent's sessions call one at `https://workloads.tenir-models.svc/<team>/<name>/v1`, with an `Authorization` header of any value, in whose place the egress gateway puts a token for the calling run or session. A workload that a model no longer lists is answered 403, in words that name it. A trial run does not call the models its workload names, as it calls no agent. |
| `repositories` | list of `GitUrl` | no |  |

### `WorkloadRef`

A workload by team and name, such as growth/release-notes.

One of: string.

## `platform/<cluster>/patches/<file>.yaml`

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `patch` | list of `PatchOp` | yes | JSON Patch operations, applied in order. |
| `reason` | string | no | Why ops approved it. |
| `target` | string | yes | The component and the object: `<component>/<name>` or `<component>/<kind>/<name>`. |

### `Op`

One of: `add` or `remove` or `replace`.

### `PatchOp`

One JSON Patch operation (RFC 6902) on a JSON pointer (RFC 6901).

| Field | Type | Required | What it is |
| --- | --- | --- | --- |
| `op` | `Op` | yes |  |
| `path` | string | yes |  |
| `value` | any | no |  |
