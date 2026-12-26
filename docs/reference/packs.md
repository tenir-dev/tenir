# Pack format

This page describes the format of a pack: the files it is made of, every field of `pack.yaml`, what its templates can use, and how Tenir renders, checks and undoes its steps. It is for anyone who wants to read the packs Tenir ships, change one, or write a new one.

If you have not met packs before, read [Concepts](../concepts.md) first. [CONTRIBUTING.md](../../CONTRIBUTING.md) says how to propose a pack change.

## What a pack is

A pack is what Tenir knows about one component: what the component needs from a cluster, how to install, check, upgrade and remove it, and at which version. A pack is data. The planner, the renderer, the keeper and the gate are code, and a pack runs none of its own.

A pack differs from a Helm chart in three ways:

- **It has steps, not one apply.** Each step is one pull request to the record repository. The keeper waits for the GitOps engine to apply it and for the step's checks to pass before it opens the next.
- **Each step says what it costs to take back.** It has a class, which the charter turns into "Tenir may do it alone", "ask" or "never", and an undo kind.
- **It names its sources.** Every requirement says where upstream states it.

Packs ship inside the Tenir release: the `tenir` binary carries them, and one release carries exactly one version of each component, tested together. [Decision record 0005](../adr/0005-one-release-one-set-of-pins.md) explains why.

## The packs Tenir ships

| Pack | Pins | Installs |
| --- | --- | --- |
| `agent-substrate` | release `v1.0.1` | [Agent Substrate](https://github.com/agent-substrate/substrate), through upstream's installer run as a Kubernetes Job. The installer runs as cluster-admin, and only this pack's Jobs run under that account. |
| `worker-pool` | release `v1.0.1` | A pool of gVisor sandbox workers, sized by the planner from the accepted workloads, tasks and agents. |
| `door` | release `v1.0.1` | Tenir's entry point for agents: Agent Substrate's own Envoy (the `envoyDataplane` image its router runs), two pods in `tenir-door` behind the Service `agents`, each with Tenir's key relay beside Envoy, on the image the keeper itself runs. Its routes and the session drivers it asks come from the record's accepted agents, by the renderer. It reaches a team's driver at the headless Service `session-driver` in `tenir-runs-<team>`, holds every ready replica, asks each every second by gRPC's health protocol whether it leads (the service `tenir.session_driver.v1.Leader`), and sends its questions and access log to the replica that answers `SERVING` alone; with none, or when the driver does not answer within 3 seconds or cannot be reached, it refuses the request itself, 503 with `Retry-After: 2`, `tenir-door-refusal: no-driver` and a sentence that names the request's id. A door pod that stops drains its agents' listener and waits for the requests in flight, at least 10 seconds and at most 315, within a grace period of 330; when its stop listener refuses, answers anything but 200 or never answers, so that the drain cannot start, it waits 10 seconds and stops, as door pods did before the drain. Envoy drains a listener at once whenever it drains one, so a change of the door's listeners does the same to callers: when a team's first agent is placed or its last one taken off, which changes the agents' listener, every connection is told to close at its next answer (`connection: close`, or GOAWAY on HTTP/2) and its caller reconnects; no request is cut. With agents and a pull Secret in the charter (`registry.pullSecret`), the user makes that Secret in `tenir-door` too, since the key relay runs Tenir's image there: the door's `pull-secret` check reads the key relay's container, says which Secret the charter names and where, with the kubelet's cause, and the install or upgrade waits on it while the registry refuses the caller; Tenir writes none. |
| `ax` | commit `28c414720e32` | [AX](https://github.com/google/ax)'s server and its PostgreSQL. Its images are built by Tenir's pipeline at the pinned commit. |
| `argo-cd` | release `v3.6.1` | Argo CD, for a cluster that has no GitOps engine. Upstream's manifest as it is, with its images pinned. |
| `cert-manager` | release `v1.21.4` | [cert-manager](https://github.com/cert-manager/cert-manager), for a cluster that has none: the certificate of KServe's webhook comes from it. Upstream's manifest as it is, with its images pinned. |
| `kserve` | release `v0.21.0` | [KServe](https://github.com/kserve/kserve)'s controller for language models (`LLMInferenceService`), its kinds, and the one preset that a model without a router needs. The files are what upstream's published charts render, with its images pinned. |
| `model-door` | release `v1.38.9` | The door of every model, `https://door.tenir-models.svc` for pods and `https://workloads.tenir-models.svc` for tasks and agents: [Envoy](https://github.com/envoyproxy/envoy) as its project releases it, two pods in `tenir-models`, on two nodes where two can take them, each with the key relay of the agents' door beside it. Its certificate for the first name comes from cert-manager, and the one for the second from Agent Substrate's signer. [What it does with a request](#the-door-in-front-of-models) is below. |
| `prometheus` | release `v3.17.0` | [Prometheus](https://github.com/prometheus/prometheus), for a cluster that has none: the numbers that a model is judged by. One pod, with 15 days on a 10Gi volume of the cluster's default StorageClass. It reads [the models and their door](#the-numbers-a-model-is-judged-by), and nothing else on the cluster. |
| `keda` | release `v2.21.2` | [KEDA](https://github.com/kedacore/keda)'s operator and its metrics server, for a cluster that has none: what gives a model more copies, or fewer, by the numbers that Prometheus has. Upstream's manifest without admission webhooks, with its images pinned. [What it may do](#what-scales-a-model) is below. |
| `tenir` | release `v0.9.0`, this release | The keeper itself, its rights, and what the engine's jobs may reach. It renders no Secret, so a sync never overwrites one that ops created. |

Only models need `cert-manager`, `kserve`, `model-door` and `prometheus`. A platform for models alone has these four, `argo-cd` and `tenir`, and nothing that tasks or agents run on. This release serves no model yet and no charter can allow one, so the keeper installs none of the four, preflight does not judge a cluster against what they ask, and `tenir copy-images` does not copy their images. All that is said of them below holds from the release that serves models. A fifth, `keda`, comes later than the four, [with the first model that may have more than one copy](#what-scales-a-model). No model can yet, so nothing installs it.

Their files are in a tree of their own, `platform/<cluster>/serving/`, which Argo CD applies through an application of its own, `tenir-serving`. A step of any other component does not wait for that application, so one of the five that is unhealthy, or that Argo CD cannot apply, does not hold it up. The application's project, of the same name, admits the kinds and the namespaces of the five and no other. Both come with the first of the five. They go once a removal has ended and none of the five is left.

The keeper reads what the cluster has of these before it plans them. It uses what is there, and never installs over it, upgrades it or removes it:

- **cert-manager.** Tenir uses the cluster's own at any version that serves `cert-manager.io/v1`, and the pack is then no part of the platform. Of one that does not serve it, that has no controller, or whose Deployments do not run, the status says what to do, and no model is served until then. Tenir tells its Deployments as the paragraph below this list says, so a controller that it finds none of these ways counts as missing.
- **KServe.** Tenir uses the cluster's own at the version that the pack pins, `v0.21.0`, and the pack is then no part of the platform. At another version it serves no model and says which version is there and which one it needs. An older one is for those who installed it to upgrade, with its controller for language models, and Tenir then uses it. Or they remove it, and Tenir installs its own: the status names what that takes away. A newer one stays as it is: models start with a release of Tenir that works with it.
- **The kinds of a model's router.** A cluster may have them without KServe, as GKE has `inferencepools.inference.networking.k8s.io`. The other one is `inferenceobjectives.llm-d.ai`. The keeper names those that are there and not Tenir's in the parameter `crdsInCluster` when it installs KServe, and every upgrade keeps that list. It knows its own by the label `app.kubernetes.io/managed-by: tenir`, since Argo CD marks no custom resource definition. It installs no KServe where one of the two is not served in the version that Tenir writes, `v1` for the first and `v1alpha2` for the other, whatever its label says.
- **Prometheus.** The keeper does not look for one: it cannot tell which of a cluster's is the right one. Where the charter names the cluster's own in `mustReuse.prometheus`, the pack is no part of the platform, and [that one scrapes the models](#the-numbers-a-model-is-judged-by). Without it, Tenir's needs a default StorageClass. On a cluster that has none, name a Prometheus in the charter, or make one of the StorageClasses the default.

- **The namespaces of the four.** `kserve`, `tenir-models` and `tenir-prometheus` go with everything in them when Tenir removes what is there. So Tenir installs nothing into one of them that somebody else made: it says which one is there, and no model is served until it is gone. The namespace `cert-manager` may be there already, since Tenir never deletes it.

A cert-manager or a KServe may have other names, or images from a mirror. The keeper finds its Deployments by the Service that its webhook calls, by their images and names, and by the labels of its chart, such as `app.kubernetes.io/name: cert-manager` with `app.kubernetes.io/component: controller`. Where a webhook is there and the keeper cannot tell what serves it, it says that, installs nothing, and proposes to delete nothing. The kinds that a removed cert-manager or KServe left do not count as one that is there.

The keeper looks again before it opens an install, an upgrade or a removal, and once more before it merges one. Where the cluster changed meanwhile, it closes the pull request, says why on it, and plans again. When it cannot read what is there, it neither opens nor merges, and says so.

**What holds one of the four holds models alone.** A pin at another version than this release's, a decline from ops, a failed step that they left, an image that the charter's registry lacks, or a cert-manager that Tenir cannot use holds all four, since half of them serve no model. Tasks, agents, the rest of the platform and Tenir's own upgrade go on. So they do while a step of one of the four is applied or fails, while ops have not answered about it, and when one that was installed well becomes unhealthy later. For the same reason the four are no part of a cluster's first build: the keeper installs them after it, each in its own pull requests.

The reverse does not hold: a change of the rest of the platform that is under way comes first. The four wait until it has ended, and a step of theirs then has its 30 minutes again.

**When Tenir itself is upgraded** while one of the four is installed or upgraded, the new release may pin another version of it. The files stay as the record has them until then. The keeper of the new release ends that change in a pull request that says why, and withdraws a decision about it that is still open. An install is taken back, and the new version is installed after it. An upgrade goes on to the new version, in the same pull request. A removal goes on as it was.

**An Argo CD of the cluster's own** needs two applications before any of the four is installed: `tenir-serving`, which applies them, and `tenir-models`, which applies the models. `tenir install --gitops argo-cd --charter` prints both, with their projects and with the Role `tenir-keeper-pin`, by which the keeper pins them, when the charter allows a model. While one of them, or the right to pin it, is missing, the keeper installs nothing for models, and the status and the pull request that it closes say what to run and to apply. With Tenir's own `argo-cd` the pack brings both applications. While that one waits at an older version, the four wait for its upgrade.

**Taking them away.** When no workload is a model any more and no model is left on the cluster, the keeper removes the four, each in its own pull request, also while the charter still allows models. KServe goes only once no `LLMInferenceService` is left on the cluster, whoever made it; until then the keeper says which are. cert-manager goes after KServe and the door, and its pull request says that nothing renews anyone's certificates after it. What the cluster had stays.

The step that removes one of the four takes its files out of the record, and Argo CD then deletes what they brought. The removal ends once Argo CD has deleted all of it but the kinds and the namespace `cert-manager`, which stay, and only then does the application go, if it was the last. A removal that has begun goes on, whatever the health of the others, and only a new install brings the component back. Nothing else for models changes until it has ended. When it takes longer than 30 minutes, Tenir asks ops: `retry` asks again after another 30 minutes, and `wait` lets it go on without being asked again. The question names what is left of the component, or says what is wrong: `tenir-serving` is missing, is not in sync, or its sync failed. Tenir takes the question back once the removal is over, and gives it its time again should it not end after all. The door's routes are in `models/`, so its removal ends once `tenir-models` has deleted them too. An install that is undone takes its files out in the same way, but nothing waits for Argo CD: when it was the only one of the four, the application stays, with nothing to apply, until a later removal has ended.

The kinds of `cert-manager` and `kserve` stay, since Argo CD tracks no custom resource definition and so never deletes one. Other users' certificates and issuers stay, and so does the namespace `cert-manager`, which holds the keys of every `ClusterIssuer`; nothing renews them any more. The namespace `kserve` goes with everything in it, and so does `tenir-prometheus`, with its 15 days of numbers. Every `LLMInferenceService` on the cluster goes before KServe does: one that is left keeps a finalizer that only KServe's controller takes off. A pack installs again over the kinds that its removal, or an install that was undone, left.

Upstream lets KServe's controller write Secrets, Deployments and roles in every namespace, which is enough to become the cluster's administrator. The pack lets it write only in the namespaces that hold models, and only what a model without a router needs: its Deployment, its Services, the Secret with its certificate and its status. The controller still reads the whole cluster, every Secret included, those of Argo CD among them, so whoever controls it can take over the cluster. A comment in `packs/kserve/pack.yaml` lists the rest. cert-manager keeps upstream's rights: it reads and writes every Secret on the cluster, and starts pods to answer ACME challenges, so the same holds for it.

### The door in front of models

A pod sends an OpenAI client to `https://door.tenir-models.svc/<team>/<model>/v1`, with a token of its own service account made for the audience `https://door.tenir-models.svc`. It trusts the certificate in the ConfigMap `door-ca` of `tenir-models`, which every account of the cluster may read. Only `/v1/chat/completions`, `/v1/completions` and `/v1/models` pass. A task or an agent has [an address of its own](#calls-from-a-task-or-an-agent).

For each request the door:

1. drops the headers by which a caller could steer the model's pods or the door;
2. verifies the token against the API server's keys, or for a task or an agent against Agent Substrate's, and looks the caller up in the model's `callers`;
3. picks a version by the weights in the record;
4. sets the objective of the class that the request names in `Tenir-Class`. A class the model does not have passes without one, and is counted apart;
5. asks that version's router which pod should answer. The router sees the prompt, the class's objective and the headers that describe the request, and no other header a caller sent. While the router is down, frozen or stopping, any ready pod of the version answers;
6. calls the pod. When the connection fails, it tries another one, for a request of up to 1 MiB.

A version that is being proven has only the path `/<team>/<model>@<id>/v1`, which admits the service account `tenir-proof` of `tenir-models-<team>`.

Without an answer of the model, a caller reads one sentence with the next step, in the form of an OpenAI error (`{"error": {"message", "type", "param", "code"}}`):

| Status | `code` | When |
| --- | --- | --- |
| 401 | `invalid_token` | the request has no token, or one that is not valid for the door |
| 403 | `caller_not_allowed` | the model does not name the caller. The sentence gives the name the door saw |
| 404 | `model_not_found` | no model has that address: the name is wrong, or the record holds the model no more |
| 404 | `model_being_proven` | the model's first version is still being proven, or its files are still being fetched, which can take hours. The sentence says which |
| 404 | `model_retired` | the model's last version is ending its answers, or its team retired it: for 30 days after, the sentence says on which day, and which team to ask |
| 404 | `unknown_path` | the model is there, and does not answer on that path |
| 400, 403 | `request_refused` | the door or the model's router cannot take a request of this form. The sentence says why |
| 429 | `model_full` | the model has no room for the request. It refuses batch work first |
| 503 | `no_pod_ready` | no pod of the model can take the request |
| 503 | `door_overloaded`, `tokens_not_checked` | the door is short of memory, or cannot read the signing keys: the cluster's for a pod, Agent Substrate's for a task or an agent |
| 504 | `no_answer_in_time` | nothing came for ten minutes |

An error of the model's own server passes as it is, and a streamed answer that breaks is cut, not rewritten. The door logs one line for each request, with the model, the class, the caller, the status, the pod and the times, and never a prompt, an answer or a path.

The routes and clusters are the ConfigMap `door-routes`, which the record holds under `models/door/` and Tenir renders from `models`, `retiredModels` and `formerCallers` in `platform.yaml`. When Tenir takes a retired model off, it leaves a note under `retiredModels` with the model's callers and the day, so that they still reach the door and read `model_retired` there. When a model drops a caller, or one is placed again under a retired name without a caller it had, Tenir leaves a note under `formerCallers`: that caller still reaches the door, and reads `caller_not_allowed` there and nothing else of the model. A note older than 30 days goes with Tenir's next change of a model, whose text says so. The note of a retired model whose name is placed again goes with that change, and all of them go with the door. Every pod takes a new version of it without a restart. The rest is the pack's own, and a change of it rolls the pods. A pod that stops finishes the answers in flight for at most ten minutes.

#### Calls from a task or an agent

Two lines in two files, and one pull request may hold both:

1. In the model's file, list the caller under `serve.callers`: `callers: [growth/triage]`. The model must be accepted already, or its callers are not settled and the gate refuses the second line.
2. In the caller's file, name the model under `reach.models`: `reach: { models: [support/support-assistant] }`. The gate refuses it while the model does not list the caller, and says whose file needs which line. This is not `reach.model`, which names the credential of a model outside.

The model's list decides who may call it. The second line opens the way to the door, which every model shares, so a task or an agent that names one model can also call any other that lists it. Name each model it calls all the same: its proof waits only for the models that its file names.

A caller of another team that the charter's `callers` does not name for the model's team goes to ops, from both sides. A task that names a model has a name of at most 33 characters, as one that names an agent.

A run or a session then calls `https://workloads.tenir-models.svc/<team>/<model>/v1`. Nothing tells the image this address: set it in the image or its command, as the base URL of its OpenAI client. The request needs an `Authorization` header of any value, so give the client any API key: the egress gateway puts a token for that run or session in its place, made for this door alone and good for 15 minutes. The image needs no certificate of the door's. It trusts the egress gateway already, as for every other host it calls. The gateway cuts an answer that sends nothing for five minutes, so ask for a long one as a stream.

The call names two things more: as `model`, the name under `model.name` in the model's file, or the model's own name where the file has none, and in the header `Tenir-Class` one of the classes under its `traffic`. The card of the task or the agent gives both. With the OpenAI client for Python:

```python
from openai import OpenAI

client = OpenAI(
    base_url="https://workloads.tenir-models.svc/support/support-assistant/v1",
    api_key="any",
    default_headers={"Tenir-Class": "chat"},
)
answer = client.chat.completions.create(
    model="support-assistant",
    messages=[{"role": "user", "content": "Which plan has single sign-on?"}],
)
```

The scenarios of a task or an agent run only once the models it names can answer them: each one lists it and has a copy that is ready, and every pod of the door has its routes and answers at `workloads.tenir-models.svc`. Until then `tenir status` says what its proof waits for, and whose file has to change where the wait does not end by itself.

A caller that the model does not list reads `caller_not_allowed`, with its name as a team writes it, `growth/triage`. A trial run calls no model.

This address is the same door, with the same pods, checks, sentences and callers, and a pod that calls it gets the same answers. It has a second name because the egress gateway trusts only the certificates of the public web and those that Agent Substrate gives the cluster's Services, and Envoy shows one certificate for one name. The Service `workloads`, its certificate, Agent Substrate's keys and the rule that lets the egress gateway in are there only while a task or an agent on the cluster names a model. The first one to name a model, and the last one to stop, roll the door's pods.

While that second name is there, a pod of the door starts only once Agent Substrate's signer has given it the certificate, and Kubernetes has no optional form of it. Pods that run go on while the signer is down. But one that is lost then, as with its node, is not replaced until the signer is back, and that holds for the calls of pods too. A certificate is good for a day, and Agent Substrate's gateway takes none that is over, so a signer that stays down for longer stops the calls of tasks and agents.

### What scales a model

KEDA sets how many copies a model has, by the numbers in Prometheus. Only a model whose number of copies can change needs it, so the keeper plans the pack `keda` with the first such model and removes it once there is none. That is a model that serves, whose file and team's share have the GPUs for four copies, and whose proof found how many calls one copy holds at most.

**Between which numbers.** Nobody says them: they follow from `allocation.gpus` in the model's file and from what the team's share leaves it. The GPUs of one copy stay free, so that a new version can be tried beside the one that serves, and two copies run at least where that leaves two, so that a lost node does not empty the model:

| Room for | Copies that serve | Kept free |
|---|---|---|
| 1 copy | 1 | nothing |
| 2 copies | 1 | the GPUs of one copy |
| 3 copies | 2 | the GPUs of one copy |
| 4 copies or more | 2 at least, and all but one at most | the GPUs of one copy |

The model's card says which it is. In the first three rows there is one number alone, and only a move to a new version changes it for a while.

What the team's other models run counts against the share. A version that one of them tries takes no copy that serves here: it waits for its GPUs, or ops are asked for them. When the file or the share itself shrinks, the copies that are too many go together, whether or not the calls need them, and the card and the pull request say how many of those that serve now that is.

**When one more comes.** One more copy comes once the servers have had more calls at a time on each for a minute, those that they work on and those that wait, than 80 out of 100 of what one copy held in the proof. Kubernetes acts only from about a tenth beyond a number, so the number is about that. The proof reads what one copy held for each class with an `slo`, at the highest load at which the class kept it when it was sent alone. It counts only where the class missed its promise at the next load, and the smallest one is taken. A proof in which no class did has not found the most that one copy holds: then nothing scales the model, and the status says so. The calls are the same series of the servers in the proof and in the trigger. How full the cache is would say less: a server keeps what it has read there, so its cache is full whether one call or thirty wait. All classes together are sent only at their lowest load, so no proof says how many calls of a mix one copy holds. A version whose proof is older than this has no such number: its copies stay as many as they are, the status says so, and the next proof of a version measures it.

**When one goes.** Once fewer have been enough for 10 minutes, one goes, and the next one 10 minutes after it at the earliest. A copy that goes takes no new call and ends the answers that it began, for up to 10 minutes.

**When it stops.** Prometheus without an answer is an error to KEDA and never "no calls". The copies stay as they are then. The status says since when and why, and once it has lasted for an hour, ops are asked once what to do about it. After the charter names another Prometheus, Tenir writes the `ScaledObject` again by itself. While there is none at all, it takes the object away, the copies stay as they are, and nothing else on the platform waits for that.

One server that Prometheus does not reach counts as full, and after five minutes the status names its pod. This has a limit: a server that Prometheus has not reached for a day, or never reached, counts as one without calls.

**With a new version beside.** KEDA goes on counting the copies of the version that serves while the new one is fetched and proven, on the GPUs that were kept free. Before the callers move, a change fixes the number at what the calls of the last ten minutes need, and they move only once the `ScaledObject` and its autoscaler are gone from the cluster. Both versions run on that many copies until the new one has taken over. With room for three copies that is one of each: the callers move while one carries them, and two serve again after that. Where the calls need more copies than fit twice, the callers stay where they are, KEDA counts on, and the status says how many GPUs would have it go on, or that it goes on in a quieter hour. Where nothing says how many the calls need, as many as serve now count. Once every call goes to the new version, the one before is held beside it for two hours and keeps its copies. The new one follows its callers meanwhile, from the number with which it took over up to as many as the GPUs give beside those that are held. Where KEDA does not scale it, it runs on all of them. A way back waits for nothing of that: it takes away what scales the new version, and the older one follows the callers again once it is alone. A model that is retired goes the same way: its number is fixed first, at what runs, and it goes once nothing scales it.

A `ScaledObject` of Tenir's is in the namespace of the team's models, with the name of the version. The pack is in `serving/` like the four, and what is said of them holds for it too, but for this:

- **It holds nothing but itself.** Where KEDA can neither be used nor installed, models are served all the same, each with the copies that it has. The status says why.
- **A KEDA of the cluster's own is used** from version 2.8.0 on, the first whose Prometheus trigger has `ignoreNullValues`: set to `false`, it makes a number that is missing an error and not a zero. It has to serve `ScaledObject` in `keda.sh/v1alpha1`, answer for the cluster's external metrics, watch the models' namespaces, and run. Of one that does not, the status says what to do. The keeper finds it by its kinds and by its operator's Deployment: its name `keda-operator` or the label `app.kubernetes.io/name: keda-operator` in any namespace, and also its image in the namespace of what answers for the external metrics. Tenir never installs over it, upgrades it or removes it. Where none runs and others have a `ScaledObject`, theirs is only away: Tenir installs none until it is back or those objects are gone.
- **One alone answers for external metrics.** The APIService `v1beta1.external.metrics.k8s.io` names one Service of the cluster. Where another than KEDA's metrics server runs behind it, such as the Prometheus adapter, Tenir installs no KEDA, and preflight and the status name the Service that holds it.
- **What it may do.** Upstream lets KEDA's operator read every object on the cluster, Secrets included, and scale anything. Here its account reads, across the cluster, two of its own kinds and the APIServices, and writes the one APIService that is its own. The ClusterRole `tenir-keda-models` has the rest: reading ConfigMaps, pods, Deployments and KEDA's kinds, writing a `ScaledObject`'s status and the autoscaler that comes of it, and setting how many copies a Deployment has. A RoleBinding in each namespace that holds models gives it to the operator of Tenir's own KEDA. Of Secrets it reads those in its own namespace alone. Two ClusterRoles of upstream's are left out, `keda:edit` and `keda:view`, which would give KEDA's kinds to everyone who may edit or view a namespace.
- **What it watches.** The models' namespaces, by name. KEDA reads that list only when it starts, so the first model of another team starts its two pods again. Models keep the copies that they have meanwhile, and no more come until they are back.
- **Who reaches it.** The metrics server takes calls on port 10250, where it asks the API server who calls. Upstream's port is 6443, which Google Cloud does not let its control planes reach on a pod: by default they reach ports 443 and 10250. The operator takes them from the metrics server alone. Tenir's own Prometheus lets the operator in, from the namespace `keda` once the pack is installed, or from that of the cluster's KEDA while Tenir uses it. Its label has to be `app: keda-operator`, as upstream's manifest and its chart write it. A Prometheus that the charter names has to let it in itself.
- **No admission webhooks.** Upstream's would refuse a `ScaledObject` that is wrong when somebody creates it. Without them KEDA says so in the object's status, but for one mistake that nothing tells: a second autoscaler for the same Deployment.
- **KServe is not restarted for it.** KServe looks once, at its start, for KEDA's kinds, to watch the objects that it makes itself for a model that has its field `scaling` set. Tenir sets that on no model.
- **Its removal** waits until Argo CD has deleted every `ScaledObject` in the models' namespaces, since only the operator takes the finalizer of one off. The namespace `keda` goes with everything in it, so Tenir installs nothing into one that somebody else made. Its kinds stay, as those of `cert-manager` and `kserve` do: [Uninstalling](../guides/uninstalling.md) names them.

### The numbers a model is judged by

A model's owner promises each class of its callers a time to the first token and a time for each one after it. The router of each version measures both, on port 9090 of its pod. Prometheus scrapes them: Tenir's own, or the one that the charter names in `mustReuse.prometheus`. No proof is judged by them: the load generator measures the calls itself. Of a model that serves, the keeper reads them every five minutes and [judges each class by them](#how-a-class-is-judged). Whether Tenir keeps the model comes from that.

A Prometheus that the charter names has to scrape three things itself. Put the namespace of each team that has a model, `tenir-models-<team>`, in the first two jobs.

The routers, from the first model on:

```yaml
- job_name: tenir-routers
  follow_redirects: false
  kubernetes_sd_configs: [{ role: pod, namespaces: { names: [tenir-models-support] } }]
  relabel_configs: [{ action: keep, source_labels: [__meta_kubernetes_pod_name, __meta_kubernetes_pod_container_port_number, __meta_kubernetes_pod_phase], regex: ".+-router-.+;9090;Running" },
    { action: labelmap, regex: "__meta_kubernetes_(?:(namespace)|(pod)_name)", replacement: "$1$2" },
    { action: replace, source_labels: [__meta_kubernetes_pod_label_app_kubernetes_io_name], regex: "(.+)-router", target_label: version }]
```

The model servers. A class is judged by one of their numbers, how many answers had a single token. The others say why a class waits. After a proof the keeper reads how full the cache was, how often a prompt was found in it, how many requests lost their place, how many waited, and how many calls a server had at a time, and writes them into the proof's entry. None of these judges anything, and one that is not there is left out and said so. By the last one [the copies follow their callers](#what-scales-a-model), so KEDA reads the same numbers here all the time. What Tenir will decide from them, such as a larger cache, needs a day of them:

```yaml
- job_name: tenir-servers
  follow_redirects: false
  kubernetes_sd_configs: [{ role: pod, namespaces: { names: [tenir-models-support] } }]
  relabel_configs: [{ action: keep, source_labels: [__meta_kubernetes_pod_label_kserve_io_component, __meta_kubernetes_pod_container_port_number, __meta_kubernetes_pod_phase], regex: "workload;8000;Running" },
    { action: labelmap, regex: "__meta_kubernetes_(?:(namespace)|(pod)_name)", replacement: "$1$2" },
    { action: replace, source_labels: [__meta_kubernetes_pod_label_app_kubernetes_io_name], target_label: version }]
```

The door, which counts the answers by their status. The router does not count an error apart, and one that comes at once passes for a fast answer:

```yaml
- job_name: tenir-door
  follow_redirects: false
  kubernetes_sd_configs: [{ role: pod, namespaces: { names: [tenir-models] } }]
  relabel_configs: [{ action: keep, source_labels: [__meta_kubernetes_pod_label_app_kubernetes_io_name, __meta_kubernetes_pod_container_port_number, __meta_kubernetes_pod_phase], regex: "door;8090;Running" },
    { action: labelmap, regex: "__meta_kubernetes_(?:(namespace)|(pod)_name)", replacement: "$1$2" }]
```

- **Its pods need the label `app.kubernetes.io/name: prometheus`,** and have to run in the namespace that the address in the charter names. No other pod is let in to the routers, the servers and the door's status.
- **It needs the right** to list and watch the pods of those namespaces and of `tenir-models`.
- **Keep these numbers.** A class is judged by them, and a rule of that Prometheus that drops one takes the verdict with it:
  - of a router, `llm_d_epp_request_ttft_seconds_bucket`, `llm_d_epp_request_streaming_tpot_seconds_bucket`, `llm_d_epp_request_total`, `llm_d_epp_request_running` and `llm_d_epp_request_error_total`;
  - of a server, `vllm:request_generation_tokens_bucket` and `vllm:request_success_total`;
  - of the door, `envoy_vhost_route_upstream_rq_xx`, `envoy_cluster_upstream_rq_xx`, `envoy_http_downstream_rq_xx`, `envoy_http_ext_proc_failure_mode_allowed` and `envoy_cluster_upstream_cx_destroy_remote_with_active_rq`;
  - and `up`, which Prometheus writes itself.

  Tenir says which one of a router's is missing, or that a server's lengths are, when nothing that happened explains it. It cannot say so of the others. A router that refused nothing, and a door that saw no answer cut and sent no call past a router, do not show those numbers either.
- **Keep these too** for [the calls that a team described](#the-calls-that-a-team-described). Without them Tenir proposes no other shape, and nothing else changes: `vllm:request_prompt_tokens_bucket`, `vllm:request_prompt_tokens_sum` and `vllm:request_generation_tokens_sum` of a server, and `llm_d_epp_request_size_bytes_bucket` and `llm_d_epp_request_size_bytes_sum` of a router.
- **Keep the labels** `namespace`, `version` and `pod` that these jobs write, the router's own `model_name`, `priority`, `streaming`, `error_code` and `le`, the server's `le` and `finished_reason`, and the door's `envoy_route`, `envoy_cluster_name`, `envoy_http_conn_manager_prefix` and `envoy_response_code_class`.
- **It has to let the keeper in.** The keeper asks `/api/v1/query` at the address in the charter, from the pods with the label `app.kubernetes.io/name: tenir-keeper` in the keeper's namespace. A NetworkPolicy around that Prometheus has to name them. The keeper has no sign-in to give, and over HTTPS it trusts only the public authorities that its image has.
- **Keep `follow_redirects: false`.** A model server that may reach nothing itself could otherwise send what it holds anywhere, through Prometheus.
- **It stores every name a caller sends as `model`,** up to a thousand for each router. Tenir's own Prometheus drops the names that are not the model's.

Tenir's own Prometheus scrapes every 15 seconds and keeps this:

| Job | What | Labels |
| --- | --- | --- |
| `tenir-routers`, the router of each version | how long a class waited for the first token, `llm_d_epp_request_ttft_seconds` | `model_name`, `priority` (the class), `streaming`, `le` |
| | the time for each token after it, `llm_d_epp_request_streaming_tpot_seconds`, and the size of the requests, `llm_d_epp_request_size_bytes` | `model_name`, `priority`, `le` |
| | the calls for which the router chose a pod, `llm_d_epp_request_total`, and those of them that still run, `llm_d_epp_request_running` | `model_name`, `priority` |
| | the calls that the router itself answered with an error, `llm_d_epp_request_error_total` | `model_name`, `priority`, `error_code` |
| | how much of a prompt the router expected in the cache, `llm_d_epp_prefix_indexer_hit_ratio`, as a sum and a count. Only a `cacheAware` router has it | `plugin_name`, `plugin_type` |
| `tenir-servers`, the servers of each version | the lengths of prompts and answers, all classes together, `vllm:request_prompt_tokens` and `vllm:request_generation_tokens` | `le` |
| | the requests that a server finished, by the reason, `vllm:request_success_total`. One with the reason `error` failed after its answer had begun | `finished_reason` |
| | the requests that run and wait, how full the cache is, the requests put back, and how many tokens were looked up and found in the GPU's cache and, as `vllm:external_prefix_cache_…`, in the one beside it | |
| `tenir-door`, the door | the answers of each model and of each version, by the hundreds of their status | `envoy_route` or `envoy_cluster_name`, `envoy_response_code_class` |
| | the connections that a version's servers closed under a call, `envoy_cluster_upstream_cx_destroy_remote_with_active_rq` | `envoy_cluster_name` |
| | the calls that the door sent to a server without a router's word, since the router did not answer, `envoy_http_ext_proc_failure_mode_allowed`. All models together | `envoy_http_conn_manager_prefix` |
| | all answers to callers, those of the door itself among them, `envoy_http_downstream_rq_xx` | `envoy_http_conn_manager_prefix`, `envoy_response_code_class` |

Every series has `namespace` and `pod` too, and those of a router or a server have `version`.

- **What it drops.** The other numbers of the three, such as the router's queues and the time of a whole answer, which nothing in Tenir is to read. The router's counts of tokens for each class are among them, `llm_d_epp_request_input_tokens` and the like: a server of Tenir's says how many tokens there are in every piece of a streamed answer, and the router counts each piece as an answer. It drops too what a router counted under a name that is not the model's: the router counts a call under any name the caller wrote, and one it refuses at once would pass for a fast answer. A model has two names: its `servedName`, and `publishers/tenir-models-<team>/models/<servedName>`, which KServe adds.
- **What one pod can do to it.** It follows no redirect, and it limits a page's size, the series it keeps of one, and their labels. A pod that goes over a limit loses its own numbers and no other's. A caller can bring a router there: the router keeps the names that callers write as `model`, of any length, and one of 170,000 characters is enough. That version then has no numbers until its router restarts.
- **What it may read.** The pods of the models' namespaces, through a RoleBinding in each to the ClusterRole `tenir-prometheus-models`, and nothing for the whole cluster. The pack brings the one in the door's namespace, and a team's comes with the namespace of its models.
- **Who reaches it.** The keeper alone, and KEDA's operator where one [scales the models](#what-scales-a-model). Prometheus asks nobody who they are, so on a cluster whose network plugin does not enforce NetworkPolicy, any pod can read these numbers.
- **What it reaches.** The models' servers and routers, the door's status, the cluster's DNS, and ports 443 and 6443, where the API server listens on most clusters. A policy cannot name the API server itself. Where it listens on another port, Prometheus finds no pod.
- **When it stops.** One pod has no other to take over, so a restart leaves a gap in the numbers. When its node is lost, Kubernetes starts it elsewhere only once the node or the pod is deleted, and where the volume can follow. The models answer as before.

#### How a class is judged

A class is judged on the last hour, by its streamed calls, in the versions that serve. A call that is not streamed has its first token with its last, so it is only counted. Tenir calls a promise kept or missed only when nothing that it did not see could turn that. Otherwise the last verdict stands, and it says why.

- **A share is exact only at an edge of the router's histogram.** For a target between two edges, such as 50 ms between 40 and 60, the promise is kept when enough calls are within the lower edge, and missed when too few are within the upper one. In between it is too close to tell.
- **Under 100 calls** say nothing of a class. Tenir says that it was so few only when the calls that nobody read could not make them 100.
- **A failed call kept nothing,** however fast its error came. The router's times do not say which calls failed. It has no time for each token of them, and none of an answer of a single token either. How many of those there can be, the servers' lengths of answers and the door's statuses say, for all classes together. So Tenir knows the failed calls of a class from two sides, and gives a verdict only when both agree. An answer that fails after it began has a good status at the door, and the server counts it as finished with an error.
- **A pod of the door or of the servers that is replaced** takes along what it counted after its last scrape. That is no more than the routers saw end in those seconds, so it seldom matters. Where it does, there is no verdict, and Tenir says which pods were not read, and when.
- **A call that the router refuses** because it has no pod or no room is one that failed. The router does not say whether it was to be streamed. In a class where every answer was streamed, it counts as one that was. In any other, the refused calls count only as calls that may have failed.
- **A call that the server refuses for what the caller sent,** HTTP 4xx, counts neither way.
- **A caller who leaves** counts neither way, whether the call still waited in the server's queue or its answer had begun. Many close a window in the middle of a good answer. But one who gives up on a server that hangs looks the same. So when the promise would be missed had the model been why they all left, it is not called kept. Tenir then says how many answers ended and how many of those kept the promise, and beside that how many callers left.
- **An answer that breaks off because a server dies** leaves the same gap. The door counts the connections that a server closed under a call, which is the most there can be of these. When they alone could turn the promise, Tenir says that so many answers broke off, and not that callers left.
- **A gap in the numbers** costs nothing while the same pods are there before and after it, since they count on. When a router came or went meanwhile, the door says how many calls nobody read. If those could turn the verdict, there is none, and Tenir says for which time. That time begins with the last scrape of the router that went, and ends when it was over or the next one was read.
- **When Tenir cannot see, it says so,** with since when and why: Prometheus does not answer, it has read no router of a version for five minutes, it does not keep a number that is needed, or its answer makes no sense. That is no verdict, and never too little traffic.
- **A call that the door sends past a router which does not answer** is in no class's numbers. The door counts these for all models together. When so many could turn "kept", the promise is not called kept, and Tenir says how many there were at most.
- **What the door refuses itself** is in no class's numbers, since no router hears of it: a token that it cannot check, or a door that is short of memory. Tenir knows how many calls that were for the whole door, all models together, with those that a router refused. It holds back a verdict only while a router was not read.

#### The calls that a team described

A proof sends a model the calls that its file describes under `traffic.<class>.shape`, and a team can only guess those before anybody calls. Once a model serves, Tenir holds its shapes against what its callers send, by the last two full days in UTC.

- **When it speaks.** Prometheus counts lengths in steps, so Tenir knows each one between two bounds. A number of the file is wrong when both bounds are 30% or more off it on both days, over at least 100 calls of the class a day. A single `prompt` is held against half of the prompts, and a range against the shortest and the longest ones. Tenir says nothing while the model is not kept, has two versions or an open question, or is being changed.
- **What it does.** It opens one pull request for the model, which changes the wrong numbers in `shape` in the team's file and nothing else. Each becomes the bound that is nearer to the file, so a number stays a number and a range stays a range. `output` changes by the same rule, in a model with one class. `sharedPrefix` gets shorter only to fit in a shorter prompt. The model's card has a line about the class that differs most.
- **What accepting does.** The file changes. The model that serves goes on as it is, with no new version and no new proof, and its next proof sends such calls. The next version takes its longest call from the file, and the pull request says how long that is.
- **What it leaves to the team.** A proposal makes the longest call of the file shorter only when it still has room for the longest prompt and the longest answer that anybody sent on those days. Else only the card says that the calls differ. So it is with a conversation, since nobody counts whether its prompt or its turns are wrong.
- **Who decides.** A member of the team approves it, and Tenir merges it. Tenir writes it anew when the numbers move by the same margin, and closes it when they no longer ask for it, or when the team changes that shape itself. Whoever closes it, Tenir proposes nothing for that class for 30 days, unless what callers send moves that far from what was proposed. It does not merge one while the file asks for another version than the one that serves. It never writes over what somebody else pushed there.
- **What is an estimate.** A model with one class has its lengths from the server, in tokens. Of one class among several, the router knows the size of the calls in bytes, and Tenir turns that into tokens by what a byte came to over all calls of that day. That differs from class to class, so there a number has to be off by 60%. Nobody counts how long the answers of such a class are.
- **What nobody counts.** A call that is longer than the version takes is refused, and is in none of these numbers. Where they reach that length, the pull request says so.

It reads lengths and counts, and nothing of what a call says or who sent it.

### What a model is in the cluster

With KServe on the cluster, Tenir's own or not, and the door in front of models on the platform, Tenir renders each model of `platform.yaml` from its entry there and from the charter: `gpus`, the team's `allocations`, `checkpoints` and `mustReuse.prometheus`. No charter can allow a model yet, so no record holds these files.

| File under `platform/<cluster>/` | What it holds |
| --- | --- |
| `system/tenir-models-<team>/models.yaml` | The namespace of the team's models, which enforces the restricted Pod Security level. Its quota: the team's GPUs with the CPU and memory that the charter gives with each, their routers, one Job that fetches a model, and one that proves a version. With the component `kserve`, the right of its controller to write there: a KServe that the cluster had brought its own. And, with the component `prometheus`, that of Tenir's Prometheus to find the pods. The account `tenir-proof`, which has no right in Kubernetes. And the keeper's right to read the logs of the pods there, the Role `tenir-keeper-logs` with its RoleBinding. |
| `system/tenir-models-<team>/fetch.yaml` | What is around the Job that fetches a model's files: its account `tenir-fetch`, which has no right in Kubernetes; a NetworkPolicy by which its pods reach DNS and port 443 and nothing reaches them; and the guard on the keeper's right to start it. This file and the next are there when the charter names `checkpoints.storageClass` and a model of the team has files to fetch. |
| `system/tenir-models-<team>/keeper-fetch.yaml` | That right, the Role `tenir-keeper-fetch` with its RoleBinding. It is applied after its guard. |
| `system/tenir-models-<team>/proof.yaml` | What is around the Jobs that prove a version: a NetworkPolicy by which their pods reach DNS and the models' door and nothing reaches them, and the guard on the keeper's right to start them. |
| `system/tenir-models-<team>/keeper-proof.yaml` | That right, the Role `tenir-keeper-proof` with its RoleBinding. It is applied after its guard. |
| `models/<team>/<model>/<id>-server.yaml` | One version's model server, an `LLMInferenceService` without a router of KServe's; the Service of its pods; who may reach them; and, from two copies on, a PodDisruptionBudget. |
| `models/<team>/<model>/<id>-router.yaml` | The version's router, llm-d's endpoint picker, with its right to read the pods, its profile, the `InferencePool` and one `InferenceObjective` for each class. |
| `models/<team>/<model>/checkpoints.yaml` | The volume of the model's files, when the charter names `checkpoints.storageClass` and the source is not a volume already. |

- **The files come before the GPU.** With `checkpoints.storageClass`, a version comes as `fetching`: it has the volume of its model, no server and no router, so no GPU waits for a download. A model whose first version is fetched has its address at the door already, and a caller reads there that the files are still being fetched. The gate counts the GPUs it will hold all the same. Once its files are there, a second change moves it to `proving`, and its server starts. Without the class, or when its source is a volume already, a version comes as `proving`. The keeper starts the fetch once the model is placed. Models are not ready in this release, so it places none and starts no fetch yet.
- **GPUs.** A copy asks for its GPUs and for nodes with the labels that the charter gives the type, so it waits rather than start elsewhere. A restart stops one copy before it starts the next, and needs no GPU more. With one copy, the version answers nobody meanwhile.
- **What restarts a model without a new version.** In the charter, a change of its GPU type's `cpuPerGpu`, `memoryPerGpu` or `nodes`; of `registry.mirror`, or of `mustReuse.registry` where that gives the mirror; and of `checkpoints.readSecret` where there is no storage class. A Tenir release too, when it brings another server, another KServe or other settings. The copies restart one after the other, so a model with one copy answers nobody until it is back. On each of these changes of the charter, the gate names the models that restart, and those that answer nobody meanwhile. When it gives a copy less CPU or memory, the team's quota gets smaller at once, and with several copies of a version the first new one may then wait for ever beside an old one. Ops put the old value back, or delete the version's old ReplicaSet: a pod of it that is deleted comes back at its old size. The gate says that too.
- **A CPU tier.** `cpuTier` is part of the copy's memory, and the server takes all of it when it starts. The engine keeps 17Gi beside it, 4Gi more for each GPU when there are several, and a small share of the tier's own size: an estimate that no run has measured yet. Tenir refuses a larger tier and says how large it may be. The gate refuses a charter that lowers `memoryPerGpu` below what the tier of a placed version needs, and names the least that is enough.
- **Where the files come from.** With `checkpoints.storageClass`, the files of a version are fetched once, by the Job `<model>-fetch-<folder>`, into the volume `<model>-checkpoints`, in a folder named by the first 12 characters of its commit, or of the SHA-256 of its address when it has no commit. The Job runs Tenir's own image, so where the charter names `registry.pullSecret`, ops make that Secret in `tenir-models-<team>` too. It has the keys of `checkpoints.readSecret` only when the files ask for a sign-in: `HF_TOKEN` for Hugging Face, `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY` for an object store, with `AWS_ENDPOINT_URL` and `AWS_REGION` where the Secret has them. The object store has to answer on port 443, the only one the Job reaches beside DNS. It tries four times in all, one after the other, and ends after 12 hours. If something in your cluster writes into the Jobs that it admits, such as a webhook that adds a toleration, a label or a CPU limit, exempt those in the namespaces `tenir-models-<team>` that have the label `tenir.dev/job: model-fetch`: the guard on the keeper's right refuses a Job that is not as Tenir made it. The server waits for the file `.tenir-complete` there and reaches no network. Without the class, KServe fetches the files into each pod, which may then reach DNS and port 443. They land on the node's own disk, once for each copy, and the disk has to hold them. Only safetensors, JSON, text, chat templates and tokenizers are fetched, never code.
- **What the Job fetches.** So far a model on Hugging Face, at its full commit; it refuses an object store. Of the weights it takes the safetensors files that `model.safetensors.index.json` names, or those at the root of a repository without that index, the same ones that Tenir judged the model by: a second copy of the weights in the repository stays there. It checks each file against the size and the hash that Hugging Face lists, SHA-256 for a large file and Git's blob id for a small one. One that does not match is fetched once more, and then the fetch fails. A file gets its name in the folder only once it is whole, so a new try keeps the whole ones and goes on with the others where they were cut. To go on, it copies what is there of such a file, up to four files, one at a time. Where the volume has no room for a copy, it fetches that file from its start. Before the folder counts as whole, the size of each file is looked at once more.
- **How a fetch ends.** Its log says at most every ten seconds how many bytes are in the volume, as `tenir-model-fetch: {"there":12000000000,"total":29000000000}`. When it fails, its last line and its termination message are `tenir-model-fetch: {"failed":"<kind>","why":"<sentence>"}`, and the sentence says what to do. It ends with status 75 when a new try can work, as after `no-answer`, `slow-down` or a fault of the volume; with 143 when it was told to stop; and with 78 when someone has to change something first: the token, the access to a gated model, a commit that is gone, a volume that is full or that the Job may not write to. The Job fails at once on 78, and otherwise tries again. A try that Kubernetes ends to drain its node does not count. A node that is lost holds the fetch up: the next pod starts only once the lost one has ended, so when the node is back, when it is deleted from the cluster, or when ops put the taint `node.kubernetes.io/out-of-service` on it. When its 12 hours are up, the Job has the condition `FailureTarget`, and `Failed` only once no pod of it is left. So read `FailureTarget` as its end, and look for its pod before you take that for gone. When Hugging Face asks to be asked less often, the Job waits as long as it is told to.
- **The volume of a model's files.** Its size is `volumeSize` in the model's entry of `platform.yaml`. A model comes with twice the memory of the GPUs of the largest node in the charter's `gpus`, and keeps that size whatever the charter says later. A change that brings a version may raise it to what the charter gives by then, and ops approve that, since a volume grows only if its class has `allowVolumeExpansion: true`. A version that may not fit beside the one that stays, by the memory of their GPUs, has to raise it. The size never goes down: for a smaller one, or where the class lets no volume grow, the team retires the model, and declares it again once Tenir has taken it off. The class cannot change either: the cluster would refuse it, and Argo CD would then apply no team's models. So while a model with such a volume is placed, the gate refuses a charter that changes, drops or adds `checkpoints.storageClass`.
- **What the keeper does with a fetch.** It fetches one model of a team at a time, since the team's quota has room for one Job. A fetch whose container has not started after five minutes, such as one whose Secret is missing, gives its place to the team's next model that could start, and comes again after it. One that failed is started again after ten minutes when a new try can work, or when ops can mend the cause outside the record: a token, an access, the room or the rights on the volume. Any other is started again after an hour. While the pod of an earlier fetch may still run, no other fetch of that model starts, even when someone deleted that pod by force and its node does not answer. The keeper has the node of such a pod in its memory alone: once it has restarted, it starts the next fetch beside it. Where both fetch the same files, the older one looks every ten seconds for a newer one in the volume, and stops once it finds it.
- **What the keeper does with a server that does not come up.** While a version is on trial, `tenir status` names the one thing that its server waits for and whose turn it is. What ops can mend, such as a node, a quota, an image or a volume, is waited for as long as it takes. Tenir stops a server that cannot come up, or whose starts keep failing:
  - It is not ready 58 minutes after its container started. Kubernetes starts it again from the beginning after an hour, so Tenir stops it while its log is still there.
  - It ended while it started: at once when it does not know the model's architecture; the second time when the GPUs or the memory beside them are too small, a file is missing or broken, or the GPU's driver fails it; the third time for any other reason. A run that had come up does not count, and a server that was up once has an hour to come up again.
  - Its nodes put three of its pods out, or refused them, for the same reason and with ten minutes or more from the first to the last: a full disk, too little memory, no GPU from the plugin. They no longer count once a later pod got past that: one that has its GPU, or one that has run for longer than each pod did that was put out.
  - Without `checkpoints.storageClass`, the server's pod fetches the files itself and holds its GPUs meanwhile. Tenir stops it once that fetch has failed for an hour since it last got on, or has run for twelve hours. A token, an access or a commit that is missing is said at once.
- **How a server that was stopped goes on.** One change stops it: `stopped: true` in the model's entry takes the server and the router away, so their GPUs are free, and a decision of the team's, `decisions/start-<team>-<model>-<version>-<n>.yaml`, says why. What was fetched into the model's volume stays; without a storage class, another try downloads it again. The gate goes on counting the GPUs in the team's share, so that the model can come back. `retry` starts the server again. When the model server does not know the architecture, `wait` takes its place: it starts the server once a Tenir release brings another model server. `leave` keeps it stopped until the team removes the decision's file. A change of the source, the calls' lengths or the GPUs in the model's `workload.yaml` answers the decision too, and so does removing that file. No change of the charter or of another model does. A model that answers callers is never stopped.
- **Who can write to that volume.** The Job runs as user and group 10001, and that user has to be able to write to the volume. Kubernetes gives a volume to the pod's group only where its storage driver takes part, which many drivers of shared volumes do not: on a volume whose root folder belongs to root, the fetch then fails, as `volume-closed`, and says who has to be let in.
- **Old files make room.** The names `<model>-checkpoints` are for these volumes alone: the gate refuses a model whose `pvc://` source names one, since a later fetch can remove its files. The Job is told which folders belong to the versions that the record places. Before it fetches, it removes the other folders whose name is one that Tenir gives, 12 characters of a commit or of a SHA-256. `lost+found`, and anything else with another name, stay.
- **How a version is proven.** Before a caller reaches a version, Tenir sends it the calls that its model's file describes, through the door, at `/<team>/<model>@<id>/v1`. Each class goes alone first, in a Job `<model>-<id>-<class>-<try>`, and then all of them at once, in the Job `<model>-<id>-<try>`. A Job that had no result is started again under the next number, for three tries in all, and the one before it still counts with what it cost. The keeper writes down what each Job came to in the ConfigMap `tenir-model-proofs-<team>` of `tenir-system`, until the proof is in the record, so a result outlives its Job's pod and its node. A model with one class has no second kind. Of a model with several, the gate asks for both. The keeper starts them, one after another, and one proof of a team at a time. It starts none before every pod of the door answers for the version, and none while what models run on is being changed. Models are not ready in this release, so it proves none yet.
- **What a proof sends.** The load comes from the promise, since the file does not say how many calls there are. An answer that only just keeps it takes `ttft` and `tpot` for each further token, and the lowest stage has one such answer in flight on average. For conversations, which are mostly pauses, it has as many as give 100 requests, and four in flight at most. The number in flight is reckoned and not measured, so a version that answers sooner has fewer. Each stage after it doubles the load. A class is done after the first stage in which it misses its promise, and after eight at most.
- **How many requests a stage has.** As many as its `goodput` needs for one to be allowed to fail, but 100 at least and 1,000 at most, which are Tenir's own limits. At 99.99% one may fail of 10,000, so of the 1,000 that are sent none may, and the entry says so. A stage sends for an hour at most. Where the answers are so long that fewer fit, the class is judged on those, by the same rule: of 36 requests that are promised at 99%, none may miss. The entry in the changelog then says on how many, and that a single miss decided when it did. A class whose longest answer, or whose conversation without its pauses, takes more than an hour cannot be proven, nor can one of which a single conversation is larger than the load generator's memory. Tenir says so on the pull request that declares the model, with what to change, and the gate refuses such a file.
- **A class that promises nothing** is sent at one load and never judged. One that cannot be sent is left out, and the entry says why. When it has no result beside the others, they were not judged at the load of all classes, so that Job is run again. After its last try the others are judged without it, and the entry names the class and says which ones were sent. When all prompts are not made in time, the class that is late is ended and the others begin.
- **When a version passes.** Each class with a promise has to keep it at its lowest stage, alone and beside the others. Every request that was sent counts: one that failed, was refused for want of room or got no whole answer in its time missed the promise. Some results say nothing of the model, and the Job is run again: the load generator died, sent fewer requests than it was told or was late with them, or the door was not reached or did not know the version yet (401, 403 and 404). So does every result of a Job behind which the server or its router was replaced while it ran, or one of their containers started again. A request that the server refuses as wrong (400, 413 and 422) ends the proof, since it would be refused again. A turn of a conversation waits for the answer before it, so a slow model gets it later than it was due. That is not the generator's delay, and the entry has it beside the other times.
- **When a miss is believed.** A load generator that stands still looks like a slow model. So Tenir counts how late the generator itself was with each request: from the time that the request was due or, for a turn that waited, from the end of the turn before it. When one in ten is later than the time between two requests, the stage says nothing. And when a class missed its promise, no more requests than may miss it may have been late by more than a tenth of `ttft`, or by more than 10 ms where that is longer. Otherwise the stage says nothing of the model. The lowest stage is then run again. A later one ends the class there, and what came before it stands.
- **What a proof costs.** The version's own GPUs, from the start of each Job to its end. The Jobs ask for none. A class with `ttft: 1s`, `tpot: 50ms` and answers of 300 tokens takes about an hour when it bears every stage. The prompts are made before a stage starts, which adds to it when they are long: about 50 seconds for 100 prompts of 30,000 tokens, at the 60,000 tokens a second that a laptop made. The entry in the changelog has the GPU-seconds of each Job, also of one that had no result.
- **What runs in a proof's Job.** Tenir's own image, and beside it [inference-perf](https://github.com/kubernetes-sigs/inference-perf) `v0.7.1`, which sends the calls. Upstream builds that image for amd64 alone, so the Job asks for an amd64 node, and a cluster without one cannot prove a model. The generator reads the model's tokenizer from the volume of the model's files, and cannot write there. Without `checkpoints.storageClass`, a container of KServe's first fetches the model's small files, without the weights, and the pod may then reach port 443 on any host. As with a fetch, exempt the Jobs with the label `tenir.dev/job: model-proof` from whatever writes into the Jobs of your cluster.
- **How a proof ends.** Its last line and its termination message are `tenir-model-proof:` and JSON: what each class did at each stage, or `{"failed":"<kind>","why":"<sentence>"}` with status 75. inference-perf's own reports are in the Job's log, one on each line that starts with the word `report`, and the result says when each stage began and ended, and has the SHA-256 of those lines: `kubectl logs <pod> | grep '^report ' | shasum -a 256`.
- **What comes of a proof.** When it is over, one pull request of the keeper's has the entry with what was measured, and what follows from it. A version that passed serves, with a weight of 100, and the gate lets that through without a person. Its callers come in once every pod of the door has the route, a moment after the merge, and `tenir status` says that it serves from then on. One that missed is never opened: its server stops, and its team gets one decision, with which class missed what, by how much and at what load, and what it can do: change the promise, take a larger GPU, or take the model off. When three tries of a Job had no result, the server stops too, and the decision is for ops, since nothing was learnt of the model. `tenir decide <id> retry` proves it again. What was measured is of the version with its image, CPU, memory and nodes, and of the KServe that runs it. When one of them changes, or the file's classes do, before its callers are in, it is written down as given up, and the proof starts again. That holds for a charter that changes alone, and for a release of Tenir with another router: Tenir writes the new server first, in a pull request that says so, proves the model on that one, and opens it with no other. A KServe that the cluster brings is the exception: the record does not have the image of its model server, so Tenir does not notice when that one changes between two parts of a proof. Another caller in the file changes nothing of that. A model whose calls no proof can send, and that was placed all the same, is stopped, with the same question as after a miss. A charter with a weekly limit for a team's proofs, in GPU-hours, holds back the part that would go over it, counted over the last seven days, and asks ops once: `tenir decide <id> spend` lets that proof go on.
- **How another version takes over.** Tenir tries it beside the version that serves, with its own GPUs, and proves it. Then the callers move one copy at a time, each step a pull request of its own. The version before stays up for two hours after the last step, without callers, and its GPUs count in the team's share until it goes. `tenir status` says until when. What the callers get meanwhile decides: when a class misses with the new version what the version before kept, every call goes back to that one. Where the two versions promise a class different times, both are judged by the looser ones, so a stricter promise that is missed sends nobody back to a slower version. The first ten minutes are not judged, since the cache of the new version is still cold. While more calls come than the new version was proven to carry, a miss counts only when the version before kept the promise with as many. A class with fewer than 100 calls in an hour, a number too close to the promise or an hour that Prometheus did not see all of tells nothing, and then the version before goes at the end of the two hours all the same. The new version is also taken back when it has answered nobody for five minutes in all, when its next copy has not come up while the callers move, within an hour or, where each copy fetches the files itself, within 13 hours, and when the model's file asks for the version before again. A router that is down is no reason, since the door sends the calls past it. The callers go back once every copy of the version before is ready, or any copy where the new version answers nobody. Until then the status says what is not up, and that ops look. The change that sends the callers back waits behind no other change that is open: the gate lets it through without a person only while it changes the weights, the phases and the classes of the model's two versions, and refuses it when it holds anything but that and what tells of it: the entry in the changelog and the question about this model. Whoever closes that change keeps the new version: Tenir does not open it again, and the version before goes when its time is over. A file that asks for the version before is still heard after that, by a change of its own. A change of the platform that waits for approval is built again after it, and who approved it reads there that they have to do so again. A version that was taken back is not tried again until its team answers the one question about it. The entry `switch-<team>-<model>-<version>-<n>` in the changelog has the proof, each step, what the hold told, and how it ended. The keeper's `--model-hold` sets another time than the two hours, for a test.
- **Who reaches a server.** The door, the version's router, and Prometheus. A server answers prompts on the port that has its metrics, so of Prometheus's namespace only the pods with the label `app.kubernetes.io/name: prometheus` come in. The Prometheus operator and the Prometheus chart both set it. The namespace is `tenir-prometheus` where the platform has the component `prometheus` and the charter names no other. It comes from `mustReuse.prometheus` when that names a Service of the cluster, as `http://<name>.<namespace>:<port>` or `http://<name>.<namespace>.svc:<port>`. With any other address, such as an IP address, a name without its namespace or a host of three parts or more without `svc`, the cluster's Prometheus does not reach the servers, the routers or the door's status. A host of two parts is always read as a Service and its namespace.
- **What a router reaches.** The version's own pods, the cluster's DNS, and ports 443 and 6443, where the API server listens on most clusters. A policy cannot name the API server itself. Where it listens on another port, the router sees no pod, never becomes ready and is started again and again, and the door spreads the requests over the pods without it.
- **How a router picks.** `blind` picks a pod at random. `cacheAware` has the profile that KServe v0.21.0 gives this router by default: it weighs a pod's queue, how full its cache is and how much of the prompt it has read before, and for a prompt that no pod has read it favours the one that took such a prompt the longest ago.
- **The classes.** Those with an `slo` have the priorities 100, 90, 80 and so on, in the order they are written. Those that are `sheddable` have -10, -20 and so on, and the router refuses them first.
- **A stop.** A server finishes its answers for up to ten minutes, as long as the door waits for them. A router has the same, since an answer passes through it. One that is frozen, and fails its liveness probe, has 30 seconds. A pod that KServe still fetches the files into, on a cluster without the storage class, does not hear the stop and holds its GPU for the ten minutes.

The end-to-end suite keeps two packs of its own under `suite/packs/`: `suite-fault`, whose check never passes, and `previous/ax`, the AX pack of the previous Tenir release, for the upgrade scenario. Neither is part of a release.

## What a service is in the cluster

No pack runs a service: it is plain Kubernetes objects, which Tenir renders from the service's entry in `platform.yaml` and from the charter's `services`, `registry` and `mayRun`. The gate refuses every service in this release, so no record holds these files yet.

| File under `platform/<cluster>/` | What it holds |
| --- | --- |
| `system/tenir-services-<team>/namespace.yaml` | The namespace of the team's services, which enforces the restricted Pod Security level. The NetworkPolicy `tenir.nothing`, which closes every pod there both ways, and `tenir.checks`, by which the checks look up names and reach the services. The quota. The accounts `service` and `tenir-scenario`, which have no right in Kubernetes and give no pod a token. |
| `system/tenir-services-<team>/guard.yaml` | The guard on the keeper's right there. |
| `system/tenir-services-<team>/keeper.yaml` | That right, the Role `tenir-keeper-services` with its RoleBinding. It is applied after its guard. |
| `services/<team>/<name>/<id>.yaml` | One version: its Deployment, the autoscaler that sets how many copies it has, and, from two copies on, a PodDisruptionBudget. |
| `services/<team>/<name>/addresses.yaml` | The Service `<name>`, which callers use at `http://<name>.tenir-services-<team>.svc` once a version serves, and the Service `<name>-candidate` of a version that is being proven or held, which only the checks may call. |
| `services/<team>/<name>/network.yaml` | The NetworkPolicies: `<name>.reach`, what the copies reach and which checks may call them; `<name>.callers`, who else may; and `<name>.calls.<team>.<callee>`, the way out to each service that lists this one as a caller. |
| `services/<team>/<name>/checks.yaml` | What the checks send, in one ConfigMap for each promise that a version is judged by, and the CronJob `<name>-check`. A service whose scenarios are all `during: proof` has no CronJob, and a draft has no such file. |

- **A copy.** It runs as the user of its image, which may not be root, with no token, no privilege and at most 2Gi of its node's disk. It asks for exactly the CPU and memory it may use. It has 5 minutes to answer 200 on the ready path for the first time. After three misses, 5 seconds apart, it gets no more calls, and after six, 10 seconds apart, Kubernetes starts it again.
- **When a copy stops**, it goes on answering for 10 seconds and the time of its longest answer, while the address forgets it. Then it gets SIGTERM and has 30 seconds to end. A change of `answerWithin` changes that pause, so it replaces the copies, one at a time.
- **How many copies run.** Kubernetes' own autoscaler keeps them between `atLeast` and `atMost`, at 70% of the CPU they ask for. Where the entry says `scaling: fixed`, `atLeast` copies run. The Deployment names `atLeast` in both cases. Where there is an autoscaler, it also carries the annotation `argocd.argoproj.io/ignore-differences`, and Argo CD leaves the count to the autoscaler. A fixed count is the record's, and one that somebody sets by hand is put back.
- **The settings reach the copy as they are written.** Kubernetes would read `$(NAME)` in a value as another variable, so Tenir writes each `$` twice in the Deployment.
- **What a service reaches.** Name lookups on port 53: the pods of `kube-system` labelled `k8s-app: kube-dns` or `node-local-dns`, and link-local addresses, where a cache on each node or the cloud's own resolver answers. A cloud's metadata service, on port 80 there, stays closed. Then the services that list it as a caller, and, when its file names a host, port 443 of every public IPv4 address. A NetworkPolicy cannot name a host. The private ranges stay closed, and so does all of IPv6, so a host that has only such an address cannot be reached.
- **The Secrets.** Ops make each credential of a service in `tenir-services-<team>`, under its name in the charter, the charter's `services.pullSecret`, and its `registry.pullSecret`, which pulls Tenir's own image for the checks. A copy waits until its credential is there.
- **The checks.** The CronJob runs a round every `checkEvery`, and at least every 10 minutes while the version before is held. Its minute comes from the service's name. It keeps as many finished rounds of each ending as the pass rule looks back over, and five more.
- **The quotas.** `tenir-services` is for the copies: twice the team's share of CPU and memory in the charter, or twice what the bounds of the placed versions allow where that is more. A copy that is ending still counts, at the size it had, so a tighter quota would stop a service's own rollout. `tenir-checks` is for the checks alone, two for each service, so that no number of them keeps a copy out.
- **A version that Tenir stopped** has no Deployment, no autoscaler and no budget. Everything else is there as if it ran. So its part of the NetworkPolicies stays while its last copies end their answers, where the version that stays has another port or names no host.
- **When a service is retired**, its copies, addresses and checks go in one change, and its NetworkPolicies stay as they were until the next, for the copies that end their last answers.

**An Argo CD of the cluster's own** needs version 3.2 or later to apply services: before that, it does not know how to try a sync again with the newest commit. `tenir install --gitops argo-cd --charter` prints the project, the application and the Role `tenir-keeper-pin` when the charter allows a service, for you to apply. From 3.6 on, a service whose fixed count gets an autoscaler keeps its copies in that change. An older one sets it to one copy until the autoscaler brings the others.

## Directory layout

```text
packs/<name>/
  pack.yaml      the pack
  templates/     manifests the renderer fills in
  upstream/      upstream's own files, taken as they are
  LICENSE        upstream's licence, when upstream/ holds anything
  proto/         API definitions that an adapter is generated from, where one exists
  installer/     the build context of an image Tenir builds for the pack (agent-substrate only)
```

The binary carries a pack's `pack.yaml`, everything under `templates/` and everything under `upstream/`. The other files are for building and reading: `proto/` is compiled into the AX and Agent Substrate clients (`tenir-ax`, `tenir-substrate`), `installer/` is the Dockerfile of Agent Substrate's installer image, and `LICENSE` keeps upstream's licence next to its files.

A pack's name is its directory's name. A file under `templates/` or `upstream/` in a directory that has no `pack.yaml` stops the packs from loading.

Each file of a pack that is not upstream's starts with the project's licence header: two `#` comment lines in `pack.yaml`, and a template comment (`{#- ... -#}`) in a template, which renders to nothing. Files under `upstream/` keep upstream's own header, and a comment in `pack.yaml` says which file of which version each one is.

## `pack.yaml` at a glance

| Field | Required | What it is |
| --- | --- | --- |
| `kind` | Yes | Always `Pack`. |
| `name` | Yes | The pack's name, the same as its directory's. |
| `tree` | No | The generated tree that holds the component's files: `system`, the default, or `serving` for what only models need. |
| `pin` | Yes | The version the pack installs, and the packs it needs. See [`pin`](#pin). |
| `rollsWith` | No | The pack whose upgrade rolls this pack's pods. See [`rollsWith`](#rollswith). |
| `after` | No | Packs whose objects apply before this pack's when the platform has them, though this pack does not need them. See [`after`](#after). |
| `defines` | No | The kinds the pack's Jobs define on the cluster. See [`defines`](#defines). |
| `images` | No | Each image the pack uses, by a name, pinned by digest. See [`images`](#images). |
| `requires` | No | What the cluster must offer, each with its source. See [`requires`](#requires). |
| `parameters` | No | The values the templates use. See [`parameters`](#parameters). |
| `moves` | No | How a move between two versions is classed. See [`moves`](#moves). |
| `steps` | No | The `install`, `upgrade` and `remove` steps. A pack without steps installs nothing. See [`steps`](#steps). |
| `checks` | No | The checks the steps name. See [`checks`](#checks). |
| `exitRecord` | No | For AX only: the runner's log lines that start and end a task's command. See [`exitRecord`](#exitrecord). |
| `patches` | No | Changes the renderer makes to the pack's own rendered objects, such as a setting in a file under `upstream/`. See [`patches`](#patches). |

A field Tenir does not know is refused, with its path. Field names are camelCase; values such as classes, undo kinds and actions are kebab-case.

The smallest complete pack is the suite's fault pack. Its one step applies a ConfigMap, and its check waits for a Deployment that never comes:

```yaml
kind: Pack
name: suite-fault
pin:
  release: v0.0.1
steps:
  install:
    - id: fault
      class: platform-install
      undo: revert
      renders: [fault.yaml]
      checks: [never-ready]
  remove:
    - id: fault
      class: platform-remove
      undo: none
checks:
  - id: never-ready
    check:
      ready: { kind: Deployment, namespace: tenir-system, name: suite-fault-never-there }
```

## `pin`

What the pack installs: exactly one of `release`, an upstream release tag, or `commit`, an upstream commit of 7 to 40 hexadecimal digits. `needs` names other packs, with the versions this one works with.

```yaml
# packs/ax/pack.yaml
pin:
  commit: 28c414720e32
  needs:
    agent-substrate: v1.0.x
```

What Tenir does with `needs`:

- Every pack named there must be in the same release. A pack that needs one the release does not carry does not load.
- A pack cannot need itself.
- A pack's objects apply after those of the packs it needs: the renderer gives each level of `needs` its own range of sync waves, and the planner installs needed packs first. A pack that must only come later, without needing the other, names it in [`after`](#after) instead.

- In an upgrade, a component waits until what it needs is at this release's version.

The version range itself, such as `v1.0.x`, is read by people. Tenir does not check it, because the packs of one release are tested together.

The `tenir` pack's `release` must equal the Tenir release it ships in. A test fails when the two differ.

## `rollsWith`

The pack whose upgrade rolls this pack's pods. The worker pool's workers must move after Agent Substrate's node agent, at Agent Substrate's own `worker-pools` step:

```yaml
# packs/worker-pool/pack.yaml
# Agent Substrate's upgrade rolls the workers at its worker-pools step, after
# the node agent has moved: the pool's template names the release.
rollsWith: agent-substrate
```

With `rollsWith: <pack>`, the renderer writes the annotation `tenir.dev/rolled-for: <pack> <version>` on the pod template of every object in this pack's files. While an upgrade of that pack has not reached its step whose action is `roll-pools`, the version is the one it moves from. From that step on, it is the version it moves to, so the annotation changes and the pods roll at that step.

When the release moves both packs, as it does with Agent Substrate and its workers, the component of this pack moves at that same step: the keeper sets its version in `platform.yaml` there, with the parameters the planner gives it, and its files render at the new release. So it has no upgrade of its own then. Before that step it keeps the files the record holds.

## `after`

Packs whose objects apply before this pack's when the platform has them. The keeper's Deployment mounts Agent Substrate's certificates once Agent Substrate is installed, and its pod waits for their signer, so in a first build, where everything applies in one sync, Tenir's objects must come after Agent Substrate's:

```yaml
# packs/tenir/pack.yaml
after: [agent-substrate]
```

A pack named in `after` counts in the sync wave as a needed one does, but only when a component of the platform uses it, and in nothing else: the planner does not read it, and Tenir installs without Agent Substrate. A pack cannot come after itself, nor after a pack it needs already.

## `defines`

The kinds that the pack's Jobs define on the cluster, as `<group>/<kind>`:

```yaml
# packs/agent-substrate/pack.yaml
defines: [ate.dev/WorkerPool, ate.dev/SandboxConfig, ate.dev/CSIDriverConfig]
```

In a first build, an object of such a kind is in the same sync as the Job that defines it, in an earlier wave, and Argo CD dry-runs every object when a sync starts. So the renderer marks every object of a kind that a pack of the platform defines with `argocd.argoproj.io/sync-options: SkipDryRunOnMissingResource=true`, beside its own options: Argo CD then skips the dry run for that object alone, and only while its definition is missing. The worker pool's `WorkerPool` is the one such object today.

## `images`

A name for each image the pack uses, with its reference pinned by digest. A reference without a digest is refused when the pack loads.

```yaml
# packs/ax/pack.yaml
images:
  server: ghcr.io/tenir-dev/tenir-packs/ax-server:28c414720e32@sha256:72c1442f497ddf1d1f6ebccc44996706337d5555ee402d46a99b8be3fee25c53
  runner: ghcr.io/tenir-dev/tenir-packs/ax-task-runner:28c414720e32@sha256:34b626563b775aedbb01f95407bcea8eb89f410fece22d6194734f5206a211f9
  runnerLayer: ghcr.io/tenir-dev/tenir-packs/ax-runner-layer:28c414720e32@sha256:7c1a1c0f94a92c130e7ea37af9f4c9f4e5e6be4b569f2e512d9255af02a5c2ec
  cli: ghcr.io/tenir-dev/tenir-packs/ax-cli:28c414720e32@sha256:b089961479d27641466b7d40f13326dc8c5b68d8cc521677f0d30e4882e4370b
  postgres: postgres:17-alpine@sha256:a77aa70e641402a21411b92b721c58d10f23b50ae5fdd2333efd22d166e1e5f7
  # What the backup step runs: pg_dump inside the database's pod, and the copy
  # of the dump onto its own volume. The same image as Agent Substrate's.
  kubectl: registry.k8s.io/kubectl:v1.37.0@sha256:5ed410ebac5dc976cc717098994dcdb29bbbd38f6bd65f582311f5be4ba719cf
```

Templates use the names, as `{{ images.server }}`. The [section on images](#how-images-are-pinned-and-mirrored) says where they come from and how they reach a cluster.

The renderer pins only what the pack lists, so `images` holds every image that the pack's manifests name, in an argument or a setting too. A pack may list images that no template names. The Agent Substrate pack lists the images its installer runs, as Agent Substrate `v1.0.1`'s manifests pin them. The keeper's platform checks fail a component when a workload one of its `ready` checks looks at runs an image whose digest no installed pack pins, so the list is what the cluster is allowed to run.

The `tenir` pack has no `images`. The keeper's image is its `image` parameter, or, when that is empty, this release's image by tag, `ghcr.io/tenir-dev/tenir:<version>`.

## `requires`

What the cluster must offer. Each requirement has an `id`, a `source` and a `check`. A `defaultStorageClass` check also takes `claims`, the volume the pack claims from that class: `tenir preflight` says its size, and reports it as unknown, since a cluster does not show whether the quota on its disks allows it. `claims` is a size, such as `10Gi`, or the pack's parameters that set the volume, `{ sizeParameter, storageClassParameter }`. The size parameter's default must be a size. Preflight then judges the size and the StorageClass that the charter gives, or the defaults, and a volume claimed from a StorageClass it names needs that class instead of a default one:

```yaml
# packs/agent-substrate/pack.yaml
  - id: default-storage-class
    source: "Agent Substrate v1.0.1, manifests/ate-install/postgres/postgres.yaml: the bundled PostgreSQL claims a 500Gi ReadWriteOnce volume without a storage class"
    check: defaultStorageClass
    claims: { sizeParameter: databaseVolumeSize, storageClassParameter: databaseStorageClass }
```

```yaml
# packs/agent-substrate/pack.yaml
requires:
  - id: kubernetes-version
    source: "Agent Substrate v1.0.1, README.md, Supported Kubernetes Releases: the latest stable release and the previous minor"
    check:
      kubernetes: { min: "1.36", max: "1.37" }
  - id: kernel
    source: "Agent Substrate v1.0.1, internal/imagecache/README.md: minimum supported kernel Linux 6.7, or 6.6.23, for overlayfs's lowerdir+ option"
    check:
      kernel: { min: "6.7", backports: ["6.6.23"] }
  - id: room
    source: "Tenir, docs/reference/upstream.md, Agent Substrate's requests as Tenir installs it"
    check:
      room: { cpu: 2310m, memory: 1824Mi, largestPod: { name: postgres, cpu: 2010m, memory: 1056Mi } }
```

The `source` is a sentence that says where upstream states the requirement: the project and version, the document and its section. It cannot be empty. When Tenir found a requirement by measuring, the source says so and names the section of [How the upstream projects behave](upstream.md) that records it.

| Check | Met when |
| --- | --- |
| `kubernetes: { min, max }` | The API server's minor release lies in the range, both ends included. |
| `apiResources: { group, resources }` | The API server serves these resources of one group, in any version. |
| `featureGates: [...]` | These feature gates are on. The API does not show feature gates, so this is always reported as unknown, with a note to check them. |
| `nodeArchitecture: [...]` | Every node has the same architecture, one of these (`amd64`, `arm64`). |
| `kernel: { min, backports }` | Every node runs at least `min`, or at least one of the `backports` in that backport's older series. A backport must be older than `min`. A vendor kernel that looks older is unknown, since it may carry the backport. |
| `memoryPressure` | Every node's kernel counts memory pressure (PSI). The API does not show it, so this is always reported as unknown, with where to look on a node. Without it, Tenir does not learn that a run was killed for memory: [How the upstream projects behave](upstream.md#usage-records) says why. |
| `defaultStorageClass` | A StorageClass is marked as the default, or, when the volume claimed names a StorageClass, the cluster has that class. With a volume to claim, it is unknown at best: whether the quota on the cluster's disks allows the size is known only once the volume is made or refused. |
| `room: { cpu, memory, largestPod }` | What the pack's own pods request. Neither may be zero. It is judged with every other pack's room and the worker pool's, as one requirement: see [Room for the whole platform](#room-for-the-whole-platform). `largestPod: { name, cpu, memory }`, optional, is the one of those pods that asks the most, which one node must have free on its own: a build that serves agents names it when no node has that much free. |
| `registry` | The workers can pull from the charter's registry. |
| `snapshotStorage` | The settings say where snapshots go (`storage.snapshotLocation`), and the Secret the object-store plugin reads, if any, is in Agent Substrate's namespace, as its metadata shows: the one the settings name, or `ate-snapshot-store-keys` for a bucket in the form of 0.8.0 and 0.8.1. Tenir never reads the Secret, and it judges no store by its kind: the first snapshot that Agent Substrate writes proves the store works. Unknown when nothing is given. |

`tenir preflight` reads a cluster and judges it against the requirements of every pack in the release but the four that only models need, or, with `--charter`, of the packs that the workload types in the charter's `mayRun` need and of the registry for every type, each as met, not met or unknown, with its source and a reason. A fact it could not read makes its requirements unknown, never met. For a charter that allows models, it also judges the GPUs that the charter describes against the cluster's nodes. See the [CLI reference](cli.md#tenir-preflight) for that and for its options. The keeper does not judge requirements again before it installs a component.

### Room for the whole platform

A pack's `room` is what its own pods request. Preflight does not judge each one alone: a cluster with room for Agent Substrate alone left the database or the workers Pending ([#200](https://github.com/tenir-dev/tenir/issues/200)). It adds up the rooms of the packs it judges and the worker pool's workers, and reports one requirement, `platform/room`. It is met when the nodes that take pods have that much CPU and memory free, beyond what the pods there request already, and the reason names each part.

| Part | CPU | Memory |
| --- | --- | --- |
| `agent-substrate`'s `room` | 2310m | 1824Mi |
| `ax`'s `room` | 200m | 384Mi |
| `tenir`'s `room`: the keeper, the agent, the console and Slack | 190m | 576Mi |
| `argo-cd` | none | none |
| The worker pool | a worker's size times the workers | |

The worker pool's size comes from the charter, the same way as the planner sizes it ([`worker-pool`'s parameters](#how-parameters-get-their-values)), but before any task is accepted: one worker for AX's canary, one for each run that a team's allocation allows at once, and one for each of the draft's. A team's run is counted as Tenir drafts a task from a trial under the draft allocation: no more CPU than the draft's, and the trial's peak memory with half again as headroom, rounded up to 64Mi, so up to 1.5 times the draft's memory. Neither is more than the team's allocation split evenly over its runs, which is the whole run without a draft. Each worker fits the largest run, plus 250m and 256Mi for its sandbox, and is never smaller than 500m and 512Mi, the canary's worker. `tenir onboard`'s charter, one team of one run at once with 1 CPU and 1Gi, and a draft of 500m and 512Mi, makes three workers of 750m and 1Gi: a trial that peaks at 512Mi is drafted 768Mi, which the team's 1Gi allows. So the platform needs 4950m and about 5.7 GiB. A task whose allocation asks for bigger runs makes every worker bigger.

`tenir onboard` counts its charter's pool, and `tenir preflight --charter` counts the pool of the charter it is given. Without a charter, preflight counts the pool at its least, one worker of 500m and 512Mi for AX's canary, 3200m and about 3.2 GiB in all, and says that the charter's allocations add more. What runs already is not counted again, since its requests are among those on the nodes: preflight reads what the pods in each pack's namespace request, and adds only what the platform needs beyond that. So a cluster where the platform stands, as after `tenir onboard down`, needs room for Tenir alone, and a worker pool that the charter makes bigger needs the difference. A pod that waits for a node still needs its room. The reason names what is there already.

`REBUILD.md` gives the same sum as one line, with the worker pool that `platform.yaml` sizes and without Tenir's own pack, which a rebuild leaves out.

## `parameters`

The values the templates use. Each parameter has a `name` and a `change`, and may have a `from` and a `default`.

```yaml
# packs/ax/pack.yaml
parameters:
  - name: namespace
    default: ax-system
    change: { class: platform-upgrade, undo: restore }
  # Empty for the cluster's default StorageClass.
  - name: storageClass
    from: cluster.defaultStorageClass
    default: ""
    change: { class: platform-upgrade, undo: restore }
  - name: databaseSize
    default: 10Gi
    change: { class: platform-upgrade, undo: restore }
  - name: tenirImage
    from: keeper.image
    change: { class: platform-upgrade, undo: revert }
```

| Field | Required | What it is |
| --- | --- | --- |
| `name` | Yes | The name templates use, as `{{ params.<name> }}`. Unique in the pack. |
| `change` | Yes | The class and the undo kind of changing the value. The gate judges a change of each parameter by its own class, so a pack with a parameter that has no `change` does not load. In the shipped packs, a parameter that decides what the cluster applies or runs, such as an image or Argo CD's `revision`, is a `platform-upgrade` or a `platform-swap`, which asks ops by default. |
| `from` | No | Where the value comes from, such as `keeper.image` or `workloads.atOnce`. It documents the source for readers; Tenir does not read it. |
| `default` | No | The value when nothing else gives one. |
| `shape` | No | What the value must be, which the renderer, and so the gate, holds: `storage-settings`, a map of Agent Substrate's storage settings by their installer names, `storage.<name>` or `gcp.projectID` and no other; `environment`, a map of environment variables by name, none of which looks like a credential, such as `AWS_SECRET_ACCESS_KEY`, or is an `LD_` variable; or `name`, a Kubernetes object's name, or empty. A template writes a map key by key, with `{% for key, value in params.<name> \| items %}`, and each value as a JSON string with `tojson`, so a map's values may hold `&`, `%`, `#` and `'` too. A map is empty by default and takes no `default`. Without a shape the value is text, a number or a flag, and a map given to it fails the render. |

[How parameters get their values](#how-parameters-get-their-values) says what fills each one.

## `moves`

How a move of the component from one version to another is classed, as a class and an undo kind:

```yaml
# packs/ax/pack.yaml
# A new commit may migrate AX's schema, or move PostgreSQL to a new major
# version, which a revert cannot take back: a restore of the backup does.
moves:
  patch: { class: platform-patch, undo: revert }
  other: { class: platform-upgrade, undo: restore }
```

- `patch` applies when both versions are release tags of the form `vX.Y.Z` with the same `X.Y`, such as `v1.0.0` to `v1.0.1`.
- `other` applies to every other move: a new minor or major release, a pre-release such as `v1.0.1-rc.1`, and every move between commits.

Without `moves`, a patch is `platform-patch` undone by `revert`, and any other move is `platform-upgrade` undone by `restore`. Every shipped pack writes its `moves` out. AX is pinned by commit, so its every move is `other`: a new commit may migrate AX's schema, or move its PostgreSQL to a new major version, so the move is undone by restoring the backup that its upgrade takes first.

## `steps`

Three lists, `install`, `upgrade` and `remove`, in upstream's own order. Each step is one pull request. Where upstream has an installer, the step runs the installer as a Job rather than copying what it does. Where upstream has an upgrade runbook, the upgrade steps follow it one part at a time.

```yaml
# packs/argo-cd/pack.yaml
steps:
  install:
    - id: argo-cd
      class: platform-install
      undo: revert
      renders: [namespace.yaml, upstream/install.yaml]
      namespace: "{{ params.namespace }}"
      checks: [server, repo-server, application-controller]
    - id: applications
      class: platform-install
      undo: revert
      renders: [projects.yaml, applications.yaml]
  upgrade:
    - id: argo-cd
      class: platform-upgrade
      undo: restore
      renders: [namespace.yaml, upstream/install.yaml]
      namespace: "{{ params.namespace }}"
      checks: [server, repo-server, application-controller]
  remove:
    - id: argo-cd
      class: platform-remove
      undo: none
```

| Field | Required | What it is |
| --- | --- | --- |
| `id` | Yes | The step's name, unique within its list. |
| `class` | Yes | What kind of change the step is. The charter says, for each class, whether Tenir makes it alone, asks, or never makes it. |
| `undo` | Yes | How the step is taken back: `revert`, `restore` or `none`. |
| `renders` | No | The files the step applies: a name under `templates/`, or `upstream/<file>` for a file taken as it is. A path that is empty, absolute or contains `..` is refused. |
| `namespace` | No | The namespace to give objects that name none and are not cluster-wide, for upstream manifests written for `kubectl apply -n`. Filled in like a template. |
| `checks` | No | The ids of the pack's checks that prove the step. Each must be one of the pack's [`checks`](#checks). |
| `action` | No | What the keeper does for this step besides applying what it renders. See [Actions](#actions). |
| `minorOnly` | No | When `true`, only a move to a new minor release takes the step. A move between commits always counts as one. |
| `byCurrent` | No | When `true`, the release the component is at renders the step, not the release it moves to. |

During an upgrade, a file that an install step renders moves at the first upgrade step whose `renders` names it, and one that no upgrade step names moves at the first step. So an upgrade step must name every install file that may not move at once, such as a Job that deploys the whole component.

A step that only grants access may have no checks, such as Agent Substrate's `installer-access`. Every other install and upgrade step in the shipped packs names the checks that prove it.

### Classes and undo kinds

The classes a pack uses are `platform-install`, `platform-patch`, `platform-upgrade`, `platform-swap`, `platform-remove`, `reach` and `allocation`. The charter's `authority` table maps each to `alone`, `ask` or `never`. In the charter that `tenir init` writes, `platform-patch` is `alone` and the others are `ask`.

| Undo | Meaning | What Tenir does when the step fails its checks |
| --- | --- | --- |
| `revert` | Reverting the commit restores the previous state. | Takes the step back, in the pull request that records the failure. |
| `restore` | The previous state needs a backup, which an earlier step takes. | Leaves the cluster as it is and asks ops. Tenir does not restore a backup itself. |
| `none` | The step cannot be undone. | Leaves the cluster as it is and asks ops. A step with no undo always goes to ops before it merges, even where the charter says `alone`. |

[How a step is checked and undone](#how-a-step-is-checked-and-undone) gives the details.

### Actions

An action is code in the keeper. A pack can name one and cannot add one. Only upgrade steps use them.

| Action | What it is for | Who does the work |
| --- | --- | --- |
| `pause-runs` | Suspends the workloads' schedules and waits for running runs to end. | The step's commit suspends every CronJob, and the keeper waits until no run is running or waiting. |
| `wrap-images` | Wraps every workload's image again with the new runner. | The keeper. |
| `apply-objects` | Applies AX's objects again. | The step's commit. |
| `prove-workloads` | Runs every workload's scenarios on its newly wrapped image. | The keeper. |
| `switch-templates` | Moves every workload to its wrapped image, and resumes the schedules. | The step's commit. |
| `remove-old` | Removes what the old version left. | The step's commit. |
| `roll-pools` | Moves every worker pool to the release's worker image. | The step's commit, through [`rollsWith`](#rollswith). |
| `backup-database` | Backs the database up before the new release can change it. | The step's own files: in the Agent Substrate and AX packs, a Job that dumps PostgreSQL onto a volume that outlives the upgrade. |

Where the work is the step's commit, the keeper does nothing of its own: the action counts as done once the GitOps engine has applied that commit, and AX's objects follow the record because the keeper syncs AX to the record's `ax/` tree after every merge.

### `minorOnly` and `byCurrent`

A step marked `minorOnly: true` is left out of a move within one minor release, such as `v1.0.0` to `v1.0.1`. No pack of this release marks one: the Agent Substrate pack backs its database up on every move, as upstream's runbook asks, and AX, pinned by commit, has no move within one minor release.

The `tenir` pack moves Tenir itself in two steps. The release the keeper runs renders the first, which changes only the keeper's image. The keeper then restarts on the new release, which continues from the changelog entry and renders the rest of its own pack:

```yaml
# packs/tenir/pack.yaml
  upgrade:
    - id: image
      class: platform-upgrade
      undo: revert
      byCurrent: true
      renders: [keeper.yaml]
      checks: [keeper]
    - id: keeper
      class: platform-upgrade
      undo: restore
      renders: [namespace.yaml, rbac.yaml, keeper.yaml, engine.yaml]
      checks: [keeper]
```

The release that plans an upgrade leaves out the steps marked `byCurrent`, because the release it moves from renders them. Tenir's move of itself is tested against fakes; it has not yet run on a cluster.

### What a component renders at each moment

A release renders only the versions it pins. A component at another version, with no change under way, keeps the files the record holds, and no template is rendered for it. That holds only for what the record a change is judged against already runs: the same pack, version and parameters there, in files that name that version. Anything else at another version is a render error. A local patch of such a component can neither join nor leave until the component has moved.

Which steps' files exist depends on where the component's change stands in `platform.yaml`:

| The component is | Its files are |
| --- | --- |
| installed, with no change under way | every install step's files |
| being installed | the install steps' files up to the step under way |
| being upgraded | every install step's files at the target version, and the upgrade steps' files up to the step under way. A file that a later upgrade step renders stays as it was committed until that step. A file no upgrade step names moves at the first step. |
| being removed | every install step's files, and the removal steps' files up to the step under way, so that a removal Job still has its account. In `serving/`, the removal steps' files alone |

Once an upgrade ends, the upgrade steps' own files go, and the component renders its install files at the new version. A file that two steps render is written once.

## `checks`

The checks that the steps name, each with an `id` unique in the pack:

```yaml
# packs/ax/pack.yaml
checks:
  - id: password
    check:
      jobComplete: { namespace: "{{ params.namespace }}", name: ax-postgres-password }
  - id: database
    check:
      ready: { kind: StatefulSet, namespace: "{{ params.namespace }}", name: ax-postgres }
  - id: healthz
    check:
      http: { namespace: "{{ params.namespace }}", service: ax-server, port: 8080, path: /healthz }
  - id: canary-task
    check: canaryTask
```

| Check | Passes when |
| --- | --- |
| `ready: { kind, namespace, name }` | A `Deployment`, `StatefulSet` or `DaemonSet` has all its replicas ready. |
| `crds: [...]` | These custom resource definitions exist. |
| `trustBundles: { signer }` | A signer publishes a trust bundle. |
| `http: { namespace, service, port, path }` | A service answers 200 on a path. |
| `pullSecretMade: { namespace, serviceAccount, container }` | No container `container` of the namespace's pods, the one that runs Tenir's image, waits to pull its image. Where the account names a pull Secret (the charter's `registry.pullSecret`), such a container that waits because a pull failed (`ErrImagePull`, `ImagePullBackOff`, `RegistryUnavailable`, `SignatureValidationFailed`) is judged by the kubelet's cause. A refusal of the caller is a wait, not a failure: a `401` or `403`, `unauthorized`, `forbidden`, `denied`, `authentication required`, `authorization failed`, `no basic auth credentials` or `invalid username/password`, as containerd and CRI-O say them. The check is unknown and says which pods cannot pull which image, with the kubelet's cause, and that the charter's `registry.pullSecret` names the Secret: if it is not in that namespace, the user makes it there, since Tenir writes none. Any other cause (`not found`, `manifest unknown`, a host that does not resolve, a timeout) fails the check: the words say the cause and name no Secret as the fix. While the kubelet backs off, its message may carry no cause (before Kubernetes 1.32): the keeper judges by the last cause it saw for that container, and a back-off whose cause it has never seen counts as a wait for the Secret, said as "the cause is not known yet". The kubelet's message keeps its last 300 characters, where the cause is, and loses a URL's user-info part, a query's values, a `Bearer` or `Basic` value and any long token-like word; a registry's host and a path stay. The keeper reads no Secret, so it cannot tell a missing Secret from a wrong credential. While the step is not yet applied and healthy, the keeper asks this check too, and says its words before the GitOps engine's. For a refusal the step waits on it, with no end of its own, and its time to apply does not run meanwhile; nothing goes to ops for it, and the step goes on by itself once the kubelet's retry pulls. For any other cause the step's time to apply runs as for any step, and a step past it goes to ops with the cause in its evidence. Another container's pull, such as Envoy's in the door's pods, is not read: it is left to `ready` and the GitOps engine's words. An account that names no pull Secret lists no pods: the check reads the account alone. The keeper reads pods and service accounts, which it already reads in every namespace, and no Secret. The door's `pull-secret` comes before `ready`, and what comes after it is not asked while it does not pass. |
| `routesHeld: { namespace, service, port, path, loaded, clustersOnly, configMap, key }` | Every pod behind a service's port holds `<version>`, the `key` of the ConfigMap as the cluster has it. The keeper reads the pods from the Service's endpoint slices that the cluster's endpoint slice controller made, leaves out the ones that are terminating, and asks each at its own address. A pod holds the version when it answers 200 on `<path><version>`, and its answer on `loaded` names the version for both `listener_manager.lds.version_text` and `cluster_manager.cds.version_text`, Envoy's readouts of the last listeners file and the last clusters file it applied whole. The door's version covers its listeners, clusters and routes, and each of the three files carries it as its `version_info`. Envoy applies listeners and clusters one at a time and keeps the rest of a file when it refuses one, and sets a readout only when it refused none, so the check fails while one pod keeps an older file, refused one listener or one cluster of the new one, or has none. It fails when the ConfigMap has no such key, when no pod is behind the port, or when one pod answers anything else, and says which pod and which file is behind. With `clustersOnly: true` the readout of the clusters alone is asked: the listeners of the door in front of models are in its bootstrap file, and come with the pod. |
| `jobComplete: { namespace, name }` | A Job has completed. It is unknown, and the keeper waits, while the Job's tries have time left: its `activeDeadlineSeconds` and two minutes for Kubernetes to end it, or 30 minutes from its start when it has no limit. It fails once Kubernetes says that the Job failed, or when that time is up, and says how many tries failed and what the last one said. |
| `poolsRolled: { to }` | Every worker pool that [`rollsWith`](#rollswith) marks for the pack in `to`, such as `agent-substrate v1.0.1`, runs its new workers. Its template and its Deployment's name `to`, the Deployment has the pool's image and size, and Kubernetes has seen that template. A `to` that names the pack alone, such as `agent-substrate`, stands for the release each pool is marked for: the roll of a settings change, at the version the pool is at. That roll alone also waits until the Deployment's `worker` container (or its only one) holds each quantity of the pool's `template.resources`, compared by value, so that a new worker size is not taken for a roll done before it starts. That atecontroller copies them unchanged is read in upstream's code and not yet seen on a cluster: a Deployment that never holds them fails the check when its time is up, with the field, the container and both values. All its workers are updated, ready and available, and no old one is left or still ending. It is unknown, and the keeper waits, for 2 hours from the last change of the pool or its Deployment. It fails after that, or once Kubernetes says that the roll passed its progress deadline. |
| `preStopSleep: { namespace, deployment, container, seconds }` | A container of a Deployment holds SIGTERM back with a native `preStop` sleep of at least `seconds`. An empty `seconds` asks for no hook: the platform row leaves the check out. |
| `argumentList: { namespace, deployment, container, flag, values }` | The container's arguments hold `flag=a,b` and the list is exactly `values` (comma-separated): none missing, none extra, in any order, in the Deployment's template and in every pod of the Deployment that has not ended, a terminating one included, and the Deployment's roll is done (its generation observed, every replica updated and available, no old one left). Agent Substrate's installer appends the router's allowed identities so, as `--ingress-allowed-spiffe-ids=`, to the container `atenet-router` of the Deployment `atenet-router` (`patchAtenetRouterAllowedSPIFFEIDs` in v1.0.1). It fails when the Deployment does not exist or has no pod, when its template's list differs, or once Kubernetes says the roll passed its progress deadline, and names what is missing and what is more than rendered, in the template and in each pod that differs. While the template is right and a pod still runs another list, or the roll is under way, it is unknown, never a pass. |
| `accessPolicies: { global, atespaces, atespace, grantedBy }` | Agent Substrate's access policies equal the rendered ones: the global policy (`global`: roles with comma-separated `members`) and the policy of each atespace named in `atespaces` (comma-separated), whose bindings are `atespace`, with `{atespace}` standing for its name. Equal means the same roles with the same set of members, in any order and repeated or not; a role with no member is no role. The keeper reads them through Agent Substrate's API with its own token, which makes it a viewer of the whole installation (`globalViewers`). It fails when a policy differs or is missing, and says how. When the API refuses the keeper the read, it fails naming the missing viewer grant once the Job `grantedBy` (`{ namespace, name }`, the access Job) has completed, and is unknown before; it is unknown too when the API cannot be asked. |
| `issuerKeys: { namespace, service, port, path }` | A service answers an HTTPS GET with 200 and a JSON Web Key Set that holds at least one key, each key an object with a `kty`. Its certificate is verified by Agent Substrate's `servicedns` trust bundle, which the keeper's pod mounts, as the only root; no redirect is followed, and the answer has 5 seconds and 1 MiB at most. For `ate-idp-server`: `https://idp.ate-system.svc/openid/v1/jwks`. It is unknown when the trust bundle is not mounted. |
| `bundleMerged: { namespace, selector, initContainer, signer }` | Each running pod that the label selector names ran its init container to its end after the trust anchors of the signer's live trust bundle (labelled `podcert.ate.dev/canarying=live`) were last written. For a pod that merges a bundle into its trust once, at its start, such as Agent Substrate's egress gateway (`merge-upstream-ca`), it fails naming the pod to restart when the authority was rotated after the pod started. It detects; it restarts nothing, and nothing in Tenir does: ops restart the pod it names. The anchors' time is that of the managed fields entry that owns `spec.trustBundle`, or the bundle's creation: another writer's label or annotation does not move it, but the signer's own change of its labels does, since it writes them in the same entry (upstream's signer writes only when its labels or its bundle differ). Pods that ended, evicted or finished, and pods being deleted are left out. A pod still in its init container is unknown for 10 minutes from its start, and fails, named, after. |
| `canaryTask` | A canary task runs a command in a sandbox, through AX. |

A check may carry `when:`, filled in like the rest of its text. It is asked only when that is not empty. Agent Substrate's four checks above, `router-identities`, `access-policies`, `issuer-keys` and `egress-trust`, render `{{ params.globalViewers }}`, written once as a YAML anchor in the pack, which is empty until the platform has an agent, so a platform with tasks alone asks none of them, and its steps and an adoption of an existing Agent Substrate leave no record of them. A pack's check of one of these four kinds without a `when` is refused. The keeper asks `router-identities` before it opens the door's install or the door's removal, whatever its `when` says, since the last agent's retirement empties it first; an upgrade of the door does not change its identity, and is not held by it. For the door's removal it asks the check of the router's list without the door, so the removal waits until no router pod lists the door, whatever the record's list holds.

A check's text fields are filled in as templates are, so `namespace: "{{ params.namespace }}"` follows the parameter.

Besides proving steps, the keeper runs every installed component's checks as part of its platform checks, except `jobComplete` and `poolsRolled`, which prove a one-time step. A check whose answer could not be read is unknown, not failed.

### The installer's Jobs

Agent Substrate's steps run upstream's installer as a Job. A Job that is safe to run again after a failure partway is tried again: three times in all, with Kubernetes' own pause between tries, inside 25 minutes (`backoffLimit: 2`, `activeDeadlineSeconds: 1500`). The next try starts only once the last has ended (`podReplacementPolicy: Failed`). The keeper gives a step's objects 30 minutes, so it waits for the last try.

| Job | Tried again | Why |
| --- | --- | --- |
| `install`, on a new install | yes | The installer applies the same manifests again, by server-side apply. It makes a key or a certificate authority only when its Secret is missing. Its database script is one transaction that keeps the roles and the schema it finds. |
| `upgrade-controller`, `upgrade-rest` | yes | Upstream's upgrade guide says that running them again is safe. |
| `upgrade-network`, `upgrade-sandbox-config` | yes | They apply the same manifests again, and wait for the same rollouts. |
| `install`, in an upgrade | no | It runs at the last step, `installer`, once the step `rest` has moved everything, with its tries. |
| `upgrade-api-server` | no | The new API server's first start changes the database. |
| `upgrade-backup` | no | It must hold the database as it was before that change. |
| `upgrade-certificates` | no | One failure stops the upgrade at its first step, where nothing else has moved yet, and ops decide. |
| `upgrade-node-agent` | no | It waits an hour for the rollout by itself. A second try would not start in time. |
| `uninstall` | no | It deletes. |

The `install` Job deploys every part of Agent Substrate, the API server included, whose first start migrates the database. In an upgrade it therefore stays as it was committed, with its settings, until the last step, `installer`. Until then the upgrade's Jobs read the new release's settings from `agent-substrate-upgrade-settings`, whose template `upgrade-settings.yaml` holds the same document as `install.yaml`'s; a test keeps the two alike. The access policy's Job, which asks the API server, moves at that step too. Two things follow:

- A parameter changed in `platform.yaml` while an upgrade is under way reaches the install's Job at the last step. With no upgrade under way it runs the Job again at once, with the parameter's own class and undo.
- A local patch of `agent-substrate-settings` is not applied to the upgrade's copy. It is applied to the install's settings at the last step.

The Jobs that are tried again keep the end of a failed try's log in the pod's status (`terminationMessagePolicy: FallbackToLogsOnError`). The keeper reads pods in every namespace already, so it shows the last three lines, without secrets, where it says that the step failed. It has no right to read the log itself.

## `exitRecord`

Only the AX pack has one. It names the messages of AX's runner log lines that start and end a task's command, which Tenir's run driver reads to learn how a run ended:

```yaml
# packs/ax/pack.yaml
exitRecord:
  started: started task command
  succeeded: task command completed successfully
  failed: task command exited with error
```

[How the upstream projects behave](upstream.md#the-exit-record) describes the log lines and why a run's result is only as trustworthy as the agent that produces it.

## `patches`

Changes the renderer makes to the pack's own objects once it has rendered them, before the record's [local patches](#local-patches). It is how a pack sets something in a file under `upstream/`, which the renderer takes as it is. Each names one object among the component's own files, `<kind>/<name>`, and holds JSON Patch operations, as a local patch does. Text in a value is a template, and sees what the pack's templates see.

The Argo CD pack sets how often Argo CD looks at the record, in upstream's `argocd-cm`, and names the values on the pod templates of the two workloads that read them when they start, so that a change rolls them:

```yaml
# packs/argo-cd/pack.yaml
patches:
  - target: ConfigMap/argocd-cm
    patch:
      - { op: add, path: /data/timeout.reconciliation, value: "{{ params.polling }}" }
      - { op: add, path: /data/timeout.reconciliation.jitter, value: "{{ params.pollingJitter }}" }
  - target: StatefulSet/argocd-application-controller
    patch:
      - op: add
        path: /spec/template/metadata/annotations
        value:
          tenir.dev/polling: "{{ params.polling }} plus up to {{ params.pollingJitter }}"
```

- A target that is not `<kind>/<name>`, or a patch with no operation, stops the pack from loading.
- A target that matches more than one object is a render error, and so is one that matches none on a component with no change under way. While a change is under way, the component's files may not hold the object yet, as when an install has not reached the step that renders it, and the patch waits for them.
- An object in a file that an upgrade keeps at its committed bytes is not patched again.

## Templates and the values they see

Templates are [MiniJinja](https://docs.rs/minijinja) templates that render to YAML. Three settings matter:

- **Undefined values are errors.** A template that names a parameter, an image or a field that does not exist fails to render, and the error names the template.
- **Nothing is escaped.** Use `tojson` to write a value as a quoted string.
- **Filters** are MiniJinja's built-in ones, plus `sha256`, which gives a text's hexadecimal digest. The shipped packs use `tojson`, `split`, `trim` and `sha256`.

A template sees these values:

| Name | What it holds |
| --- | --- |
| `cluster` | The cluster's name in the record, such as `lab`. |
| `component.name` | The component's name in `platform.yaml`, such as `tenir-workers` for the worker pool. |
| `component.pack` | The pack's name. |
| `component.version` | The version the pack pins, such as `v1.0.1`. A release renders no other, and keeps the files of a component that is still at another. |
| `images.<name>` | Each of the pack's images, as the cluster pulls it: the pinned reference, or its copy in the charter's mirror. |
| `params.<name>` | Each parameter's value. |
| `installed` | The packs of the platform's components whose install is done, by pack name. A component that an upgrade or a removal moves stays in it until it leaves the platform, or in `serving/` until its removal starts. The `tenir` pack uses it, so that the keeper mounts the certificate that Agent Substrate issues once `"agent-substrate" in installed`, and the `prometheus` pack, to let in KEDA's operator. A pack's checks see it empty. |
| `serving` | True where Argo CD applies `serving/`: from the first component there until a removal has ended with none left. Only the `argo-cd` pack uses it, for the project and the application `tenir-serving` and the keeper's right to pin it. A pack's checks see it false. |
| `servesModels` | True once the platform can serve a model: Tenir's KServe is installed, or the door in front of models is on the platform, which is so where the cluster had its own KServe. The `argo-cd` pack then renders the models' project and application, and the `tenir` pack lets the keeper read the models' kinds. A pack's checks see it false. |
| `servesServices` | True while Argo CD's component has `services: true`, which says that the charter allows services, or while a service is placed. Only the `argo-cd` pack uses it, for the project and the application `tenir-services` and the keeper's right to pin it. A pack's checks see it false. |
| `nothingForApps` | True where the platform can serve models or services and has no task and no agent placed, so that nothing is rendered under `apps/`. Only the `argo-cd` pack uses it: Argo CD cannot compare an application whose path is missing, so `tenir-apps` then takes the cluster's directory and counts only what is under `apps/`. A pack's checks see it false. |
| `building` | True while the cluster is empty or its first build is under way: `platform.yaml` holds nothing but Argo CD and Tenir as `tenir install` applied them, or has `build`. Only the `argo-cd` pack uses it, to give `tenir-system` `retry: { limit: 0 }` then, so that a wave that fails stops the build's sync instead of being retried past. A pack's checks see it false. |
| `keeperNamespace` | Where the keeper runs: the `namespace` of the platform's Tenir. Only the `prometheus` pack uses it, to let the keeper alone in. A pack's checks see it empty. |
| `models.namespaces`, `models.served` | The platform's models: the namespaces of their teams, each once and sorted, and for every model its `namespace`, its `name` and its `servedName`, the name that callers send. Only the `prometheus` pack, for what it scrapes and reaches, and the `keda` pack, for what it watches, use them. A pack's checks see both empty. |
| `webhooks` | The names of the Secrets that hold the crews' webhook addresses, as the charter's `notify` names them. Only the `tenir` pack uses it, to let the keeper read those Secrets and no other. |
| `registry` | The registry's Secrets, as the charter's `registry` names them: `pushSecret`, `readSecret` (the charter's `readSecret`, or else its `pushSecret`), `pullSecret` (empty when the charter names none), and `named`, true when the charter names them. Without `registry`, the Secrets of the older `mustReuse.registry`: `tenir-registry-push`, `tenir-registry-read`, and no pull secret. Only the `tenir` pack uses it: the keeper mounts the read Secret, and Tenir's service accounts name the pull secret. |

The worker pool's template:

```yaml
# packs/worker-pool/templates/workerpool.yaml
apiVersion: ate.dev/v1
kind: WorkerPool
metadata:
  name: {{ component.name }}
  namespace: {{ params.namespace }}
spec:
  replicas: {{ params.size }}
  workerImage: {{ images.worker }}
  sandboxClasses:
    - name: gvisor
      configRef:
        name: gvisor-default
  template:
    resources:
      requests:
        cpu: {{ params.workerCpu | tojson }}
        memory: {{ params.workerMemory | tojson }}
      limits:
        cpu: {{ params.workerCpu | tojson }}
        memory: {{ params.workerMemory | tojson }}
```

`sha256` lets an object change when something it reads changes. Agent Substrate's install Job carries the digest of its settings document, so new settings make a new Job:

```yaml
# packs/agent-substrate/templates/install.yaml
  template:
    metadata:
      annotations:
        tenir.dev/settings-sha256: {{ settings | sha256 }}
```

### What the renderer writes

Each rendered template must be one or more YAML documents, and each document a Kubernetes object with `apiVersion`, `kind` and `metadata.name`. Empty documents are skipped. The renderer then:

- writes the objects to `platform/<cluster>/<tree>/<component>/<file>`, where `<tree>` is `system` unless the pack names another, and `<file>` is the template's name, or the upstream file's name without `upstream/`;
- starts the file with a line that names the pack and version and says to change `platform.yaml`, or add a patch, instead of the file;
- writes the YAML in one stable form, so that the same record and packs always give the same bytes;
- gives every object Argo CD's `argocd.argoproj.io/sync-wave`: 100 for each level of `needs` below the pack, counting a pack it comes [`after`](#after) when the platform has it, plus the step's position in the build, so that a sync on an empty cluster applies the steps in order;
- gives every Job `argocd.argoproj.io/sync-options: Force=true,Replace=true`, so that a Job is created again when its manifest changes;
- gives every object of a kind that a pack of the platform [`defines`](#defines) `argocd.argoproj.io/sync-options: SkipDryRunOnMissingResource=true`.

The worker pool needs Agent Substrate, so its objects are at wave 100, and Agent Substrate defines its `WorkerPool`. For a cluster `lab` whose workloads need five workers of 2 CPU and 4 GiB, it renders `platform/lab/system/tenir-workers/workerpool.yaml`:

```yaml
# Generated by Tenir from the worker-pool pack at v1.0.1. Change platform.yaml, or add a patch, instead of this file.
---
apiVersion: ate.dev/v1
kind: WorkerPool
metadata:
  annotations:
    argocd.argoproj.io/sync-options: SkipDryRunOnMissingResource=true
    argocd.argoproj.io/sync-wave: "100"
  name: tenir-workers
  namespace: tenir-workers
spec:
  replicas: 5
  sandboxClasses:
  - configRef:
      name: gvisor-default
    name: gvisor
  template:
    resources:
      limits:
        cpu: "2"
        memory: 4Gi
      requests:
        cpu: "2"
        memory: 4Gi
  workerImage: ghcr.io/agent-substrate/substrate/ateworker-gvisor:v1.0.1@sha256:fd0c6a46d6c69d485856171e632906e774594bea9d00011a4d7038be3e084a2a
```

`tenir render --cluster <cluster>` writes a record's generated tree, and `--out <dir>` writes it elsewhere, so you can see what a pack change renders. The keeper and the gate use the same renderer.

### Files under `upstream/`

Files under `upstream/` are not templates. The renderer takes them as they are, and changes two things:

- every text that names one of the pack's images by its tag alone, as upstream manifests do, is pointed at the pinned reference, or at its copy in the charter's mirror: an `image:`, an argument such as cert-manager's `--acme-http01-solver-image=`, or the JSON that KServe keeps in a ConfigMap. An image that the pack pins on `docker.io` is also found without that registry in its name;
- when the step has a `namespace`, objects that name no namespace and are not of a cluster-wide kind get it.

Anything else the pack changes in them, it names in [`patches`](#patches).

The Argo CD pack applies upstream's `manifests/install.yaml` this way. Its comment says which file of which version it is:

```yaml
# packs/argo-cd/pack.yaml
# upstream/install.yaml is Argo CD v3.6.1's manifests/install.yaml as it is
# (https://raw.githubusercontent.com/argoproj/argo-cd/v3.6.1/manifests/install.yaml),
# with upstream's licence in LICENSE. It names its images by tag; the
# renderer pins them to these digests.
images:
  argocd: quay.io/argoproj/argocd:v3.6.1@sha256:296e3d74f449b2ce45265613fcb68c18ed7366488360c8ea32f5f2a93d2e5c54
  dex: ghcr.io/dexidp/dex:v2.46.0@sha256:933fcd3f523338c847b88ef84a7145fb2fcb7b9917f08418612afeaaa2001777
  redis: public.ecr.aws/docker/library/redis:8.10.1-alpine@sha256:ef216d85ec44f4fdf7c0e6df2d1757a4734ed32fbb278cabd3181b5a27353b79
```

The AX pack also carries upstream's manifests under `upstream/`, for comparison. Its steps render Tenir's own templates, and no step renders those copies.

### Local patches

When a generated object does not fit a cluster and no parameter covers it, a local patch under `platform/<cluster>/patches/` changes it: JSON Patch operations on one generated object, named `<component>/<kind>/<name>`. A patch that matches no object, or more than one, is a render error. The [record reference](record.md) describes the patch file.

## How parameters get their values

A template sees, for each parameter:

1. the value the component's entry in `platform/<cluster>/platform.yaml` gives under `parameters`, if any;
2. otherwise the parameter's `default`.

A parameter with neither is a render error, and so is a value under `parameters` that names no parameter of the pack.

A value in `platform.yaml` is text, a whole number or a flag. Text may not hold a line break, nor any of `"` `'` `#` `{` `}` `[` `]` `&` `*` `!` `|` `>` `%` `` ` ``, nor a colon followed by a space, nor end with `:`, so that a value can never write YAML of its own. A comma is allowed, as a list's separator.

The keeper's planner writes the component's entry, with the values it knows, when it plans the component's install or upgrade:

```yaml
# platform/lab/platform.yaml
components:
  - name: agent-substrate
    pack: agent-substrate
    version: v1.0.1
    parameters:
      routerIdentities: spiffe://cluster.local/ns/ax-system/sa/ax-server,spiffe://cluster.local/ns/tenir-system/sa/tenir-keeper
      globalOwners: system:serviceaccount:ax-system:ax-server
    reason: Tasks run in gVisor sandboxes on Agent Substrate.
  - name: tenir-workers
    pack: worker-pool
    version: v1.0.1
    parameters: { size: 2, workerCpu: "1", workerMemory: 2Gi }
    reason: The accepted workloads' runs, and AX's canary task.
```

Every parameter of the shipped packs, with what fills it:

| Pack | Parameter | `from` | Default | Change | The planner fills it with |
| --- | --- | --- | --- | --- | --- |
| `agent-substrate` | `namespace` | | `ate-system` | `platform-upgrade`, `restore` | |
| | `snapshotSettings` (`storage-settings`), `snapshotPlugin` (`environment`), `snapshotSecret` (`name`) | `charter.snapshotStorage` | empty | `platform-upgrade`, `restore` | the charter's `snapshotStorage`, unchanged: Agent Substrate's storage settings, which go into the installer's settings under their own names; the object-store plugin's environment, which goes into the ConfigMap `ate-snapshot-store`; and the Secret in `ate-system` that both sidecars read. Every cluster, kind's too, needs a store: the installer has none of its own |
| | `snapshotEndpoint`, `snapshotBucket`, `snapshotRegion` | `charter.snapshotStorage` | empty | `platform-upgrade`, `restore` | the bucket that a charter of Tenir 0.8.0 or 0.8.1 names, with the region `us-east-1` when it names none, rendered as they render it, with the Secret `ate-snapshot-store-keys` |
| | `imageCredentialProviderConfig`, `imageCredentialProviderBinDir` | | empty | `platform-upgrade`, `revert` | the charter's `imageCredentialProvider`. Without it, an upgrade keeps what ops set in `platform.yaml`. They are two paths on the nodes: the image credential provider's config file and the folder of its plugins. Needed when the registry asks the nodes to sign in. Set both or neither. On GKE, for example, they are `/etc/srv/kubernetes/cri_auth_config.yaml` and `/home/kubernetes/bin` |
| | `databaseVolumeSize`, `databaseStorageClass` | `charter.databaseVolume` | `500Gi`, empty | `platform-upgrade`, `revert` | the charter's `databaseVolume`, on a new install: the size of the volume that Agent Substrate's PostgreSQL claims, and the StorageClass it is made from, the cluster's default when empty. A cloud's disk quota must allow the size. The installer makes the volume once, so an upgrade keeps the values the platform was installed with, whatever the charter says by then. Kubernetes refuses a change to a StatefulSet's volume claim: a new value in `platform.yaml` on an installed platform fails the install's Job, and the change is undone |
| | `routerIdentities` | `platform.routerIdentities` | | `reach`, `revert` | AX's server and the keeper, as SPIFFE IDs, and the door's, `spiffe://cluster.local/ns/tenir-door/sa/door`, once the record has an accepted agent |
| | `globalOwners` | `platform.globalOwners` | | `reach`, `revert` | AX's server account |
| | `globalViewers` | `platform.globalViewers` | empty | `reach`, `revert` | the principals that read all of Agent Substrate's state and write none: the keeper's account, once the record has an accepted agent. The access policy gets a `viewer` binding only when it is not empty |
| | `agentTeams` | `workloads.agentTeams` | empty | `reach`, `revert` | the teams with an accepted agent, separated by commas. The access Job makes an atespace named after each, and writes its access policy with `system:serviceaccount:tenir-runs-<team>:session-driver` as the only editor |
| | `rolloutTimeout` | | `5m` | `platform-patch`, `revert` | |
| | `tryAgain` | `planner.newInstall` | empty | `platform-upgrade`, `revert` | `true` on a new install, so that [its Job is tried again](#the-installers-jobs). A component installed without it keeps its Job, and an upgrade drops the value |
| `worker-pool` | `namespace` | | `tenir-workers` | `platform-upgrade`, `restore` | |
| | `size` | `workloads.atOnce` | | `allocation`, `revert` | one worker for each run that may exist at once, trials included, plus one |
| | `workerCpu`, `workerMemory` | `workloads.largestLimit` | | `allocation`, `revert` | the largest run's allocation, plus room for the sandbox |
| | `preStopSeconds` | `workloads.agents` | empty | `platform-upgrade`, `revert` | `30` once the record has an accepted agent. A Job applies a native `preStop` sleep of this many seconds to the `worker` container of atecontroller's Deployment, server-side as the field manager `tenir`, because the WorkerPool has no field for it. The workers then hold SIGTERM back while the session drivers suspend their sessions, and every worker takes this long longer to end. A new value restarts every worker and gives the hook's Job a Role that may patch the workers' Deployment, so it is a `platform-upgrade`, as a move of the pool is, which asks ops under the charter `tenir init` writes. Empty, the pack renders no hook |
| `ax` | `namespace` | | `ax-system` | `platform-upgrade`, `restore` | |
| | `storageClass` | `cluster.defaultStorageClass` | empty | `platform-upgrade`, `restore` | the cluster's default StorageClass, when it has one |
| | `databaseSize` | | `10Gi` | `platform-upgrade`, `restore` | |
| | `tenirImage` | `keeper.image` | | `platform-upgrade`, `revert` | the keeper's image, which AX's password Job runs |
| `door` | `namespace` | | `tenir-door` | `platform-upgrade`, `restore` | |
| | `serviceAccountIssuer` | `cluster.serviceAccountIssuer` | `https://kubernetes.default.svc.cluster.local` | `reach`, `revert` | the issuer that the cluster's API server names for service account tokens, which pods send to the door, when it is not the default; empty when it is. The keeper reads it at each tick, where the record has an agent or the door, from the API server's discovery document, `/.well-known/openid-configuration`, with its own account, and takes only an `https` URL of at most 512 characters. A managed cluster's API server often names its own. The door trusts tokens of this issuer and of Agent Substrate's, so a change decides who may reach the door. Tenir sets it in the door's install, which the gate judges as the install, under the charter's class for `platform-install`; a later change of it, in a settings change of a door in place or with an upgrade of the door, is judged by this `change`, `reach`. A person's change of it is refused, as of every generated file. While the keeper cannot read the issuer, or reads Agent Substrate's own issuer of actor tokens, it installs no door, and a door in place keeps its value; the door's install pull request that `main` moved past waits for a read, under the status `awaitingIssuer`, for an hour at most from the first read that failed, and is then caught up as any other. A wrong value leaves the door refusing every pod's token, since the key relay serves no key while the API server names another issuer |
| `kserve` | `crdsInCluster` | `cluster.crds` | empty | `platform-upgrade`, `restore` | the kinds of a model's router that the cluster has from someone else, separated by commas. The keeper reads them when it plans the install, and an upgrade keeps the list |
| `model-door` | `serviceAccountIssuer` | `cluster.serviceAccountIssuer` | `https://kubernetes.default.svc.cluster.local` | `reach`, `revert` | as the agents' door's, read where the charter allows a model |
| `prometheus` | `kedaNamespace` | `cluster.keda` | empty | `reach`, `revert` | the namespace of the cluster's own KEDA while it scales Tenir's models, so that its operator is let in. The keeper fills it with the install, or by a settings change, and keeps it while that KEDA is broken or could not be read |
| `argo-cd` | `namespace` | | `argocd` | `platform-upgrade`, `restore` | |
| | `recordRepository` | `keeper.recordRepository` | | `reach`, `revert` | the record repository, as Argo CD clones it |
| | `revision` | | `main` | `platform-upgrade`, `revert` | |
| | `polling`, `pollingJitter` | | `30s`, `10s` | `platform-patch`, `revert` | |
| | `services` | `charter.mayRun` | empty | `platform-patch`, `revert` | `true` once the charter allows services: Argo CD then has the project and the application that apply them. The keeper fills it with the install, or by a settings change, and takes it back once the charter allows no service and none is placed |
| `tenir` | `namespace` | | `tenir-system` | `platform-upgrade`, `restore` | |
| | `image` | `keeper.image` | empty | `platform-upgrade`, `revert` | the keeper's image |
| | `recordRepository` | `keeper.recordRepository` | | `reach`, `revert` | the record repository |
| | `gitHost` | | `github` | `platform-swap`, `revert` | |
| | `engineModelCidrs` | | empty | `reach`, `revert` | |
| | `engineModelPorts` | | `443` | `reach`, `revert` | |
| | `registryEndpoints` | `keeper.registryEndpoints` | empty | `reach`, `revert` | where the keeper and its Jobs reach a registry elsewhere than at its name, from `tenir keeper --registry-endpoint` |
| | `registryRead` | `keeper.registryRead` | empty | `reach`, `revert` | for a charter with the older `mustReuse.registry`: `required` when the keeper reads the registry with the Secret `tenir-registry-read` and never without it, from `tenir keeper --registry-read`. A charter that names its Secrets under `registry` needs none: the keeper reads with them, and never without them |
| | `gitopsEngine` | | `argo-cd` | `platform-swap`, `revert` | |

The planner fills values by parameter name, in code; `from` only tells a reader where each value is meant to come from. On a platform of tasks alone it does not change the values of a component that is already installed at the release's version: the worker pool keeps the size it was installed with until the component is next installed or upgraded.

On a platform that has or had an agent, the planner also compares the values that the workload types decide with those in `platform.yaml`: `routerIdentities`, `globalOwners`, `globalViewers` and `agentTeams` of `agent-substrate`, `preStopSeconds`, `size`, `workerCpu` and `workerMemory` of `worker-pool`, and `serviceAccountIssuer` of `door`, against the issuer the cluster's API server names. The door's templates do not read `serviceAccountIssuer` themselves: the renderer gives it to the key relay's arguments in `door.yaml` and to the listeners in `config.yaml`, so a change of it runs the door's install step again. A platform has or had an agent when the record holds an accepted one, or when `platform.yaml` holds the door, the door's identity among `routerIdentities`, or a value in `agentTeams`, `globalViewers` or `preStopSeconds`. Without an accepted agent, the pool's `size`, `workerCpu` and `workerMemory` are left as they are, as on a platform of tasks alone: once the last agent retires, the pool loses its drain hook and keeps its size until it is next installed or upgraded. When the values differ on a component at the release's version with no change under way, the keeper opens a settings change before any other change of the plan, one at a time, and grants last: the worker pool's first, then Agent Substrate's, then the install that needs them, so that ops who decline the pool's change have granted nothing yet. The pool's change that takes its drain hook off comes after the plan's removals instead: the router drops the door, then the door goes, then the pool loses its hook. A settings change changes those values in `platform.yaml`, with no change marker, and every file that renders from them, on the branch `settings-<component>-<hash>`, where the hash stands for each value before and after, with `-<n>` after it when the same change was made before. The gate judges each value by its `change`, and the component's install steps that render one run again: Argo CD applies their objects, and a Job whose bytes changed runs again. Agent Substrate's install step is the installer's whole deploy, run again as cluster-admin; the keeper does not wait for the Jobs it reran, and on a platform installed without `tryAgain` a run that fails is not tried again. Checking that the router and the access policies hold the new values needs Agent Substrate's own checks of them.

A change of the worker pool that restarts or removes workers goes, while the record has tasks, as the pool's upgrade step goes for them. A new drain hook and a new `workerCpu` or `workerMemory` change the workers' pod template, so atecontroller's Deployment replaces every worker, a tenth at a time; a smaller `size` ends the workers Kubernetes picks; a worker that ends passes SIGTERM to its runs. Its first pull request puts the pool under change at its `pool` upgrade step, at the version it is at, with its settings as they were: every task's schedule pauses, and the gate judges it as that step. The keeper then waits for the runs in flight to end, as an upgrade's `pause-runs` does, and opens the pull request that brings the new settings. The change ends, and the schedules go on, only once every worker is the new one: the step waits on the pack's `workers-rolled`, the `poolsRolled` check an upgrade of the pool waits on, which for this change alone does not pass while the Deployment lacks the pool's new worker size, as it does until atecontroller has copied it, and, when the pool has a drain hook, on `hook-applied`, the hook's Job completed, since the Job patches the Deployment only once Argo CD has applied it. A smaller pool's roll is over once the Deployment has the pool's size and no worker still ends. If ops close the pull request that brings the settings, the keeper lifts the pause and records the decline of what that pull request brought: a workload accepted during the wait may have moved the values since the pause opened. A pause that Argo CD does not apply within a step's time, or whose wait fails, fails as an upgrade's step does: it is undone, so the schedules go on, and a decision asks ops whether to try again. If they answer `leave`, the plan waits on the values they left, not on other values the record asks later, and the status says which change ops left and what waits on it; a decision is answered once, so the keeper asks again only when the record asks other values, or when the crew that owns the decision takes the `leave` back by removing the decision's file from `main`. A step that fails later keeps the schedules paused while ops decide, and its decision says so; `leave` then lifts the pause, and the pool keeps the settings the change brought, with no roll back. The status says, while the change waits, since when the schedules are paused, and so does it when ops close a pull request that would lift the pause or carries their decision, naming the one that lifts it. Only this marker stays at its component's version: the record reads it only with a settings change's entry and the schedules paused, and the gate refuses it on any component but the worker pool, and at any step but `pool`. Its changelog entry's undo is a revert of the parameters. A larger pool, and a drain hook taken out of the record, restart no worker and go in one pull request. Sessions do not pause: each worker holds SIGTERM back while its team's session driver suspends its sessions.

While a team has a placed agent, a change that restarts or removes the worker pool's workers waits, before it starts, until every such team's session driver leads, since the driver is what suspends a team's sessions on a worker that ends: the keeper opens nothing of it, pauses nothing and merges nothing until then. These changes are a settings change of the pool that restarts workers, an upgrade of the pool, Agent Substrate's upgrade, whose `worker-pools` step rolls the pools, and a repair that reverts a change of the pool. A driver leads when the Lease `tenir-session-driver` in `tenir-runs-<team>` is held by a ready pod of the Deployment `session-driver`, by name, and the keeper has seen the Lease renewed within its duration. The keeper judges that by its own clock alone: it keeps the Lease's `resourceVersion` and when it first saw it, and the Lease is fresh when it changed since the last look, or has been unchanged for less than its duration since the keeper saw it change; a first look proves nothing, so the keeper looks again a renewal apart, up to its checks' tries, and the next tick goes on from there. A team seen without a leader counts as leading again only once its driver has led for a minute, four of the Lease's durations, so that a driver that flaps stays held. The drivers are read again inside a change under way, for a driver lost in the middle: before the pull request that brings the new settings, before the `pause` and `worker-pools` steps of Agent Substrate's upgrade, and before any of these pull requests merges. A failed step's undo restarts no worker in this release, since those steps undo by restoring, and does not wait. A pull request of such a step that is open while a driver does not lead stays open, with its approval, and Tenir says once on it why its merge waits; inside a change under way, where the step before it fails once the wait is overdue, Tenir then closes it. It merges only on the main it was made on and while it is the plan's step: when main moves beside it, as Tenir's release, a workload's coming-off or a person's merge moves it, Tenir closes it with its own mark, which records no decline, and opens the step again from main as it is, under the same wait; when the plan no longer leads to it, as after a release that plans another version or a pin, Tenir closes it the same way and opens what the record leads to now, if anything. The approval given to it does not carry over. The gate does not read the cluster, so that pull request keeps its gate passed, and a person can still merge it by hand; Tenir's comment says what that does for its kind. A pull request that restarts the workers (a roll, the pool's own upgrade, the step that brings a settings change's new settings, a settings change that does not pause, a repair that reverts the pool) restarts them while a team's driver does not lead, and that team's sessions lose what they wrote since their last save. A `pause` pull request pauses every task's schedule while the roll after it is still held, until every team's driver has led for a minute; if a team's driver does not lead within an hour of when Tenir first saw it down, the pause step fails and its undo lifts the pause. Agent Substrate's first pull request starts the upgrade, whose steps go on until its pause, which waits for the drivers. The keeper's status, `awaitingDrivers`, names the step, the teams and since when, with what it read, and says when the schedules are already paused; the keeper's metric counts it under `awaiting_drivers`. Before a change starts, nothing of it has begun: Tenir's own release still moves, since it may bring a driver that leads, a task that is no longer accepted still comes off, and everything else of the plan waits, one change at a time, as it does behind any change; the wait has no end of its own but the drivers leading, ops can take the change away by closing its first pull request when it is open, which declines the change, or, for an upgrade, by a pin of the component in the charter at the version it runs, and after an hour the charter's ops are told once, with the way out. Inside a change under way, nothing else of the platform moves, as behind any change under way; after an hour the step before the one that waits fails with the check `session-drivers`, and the decision for a failed step asks ops. While ops decide, the keeper keeps looking at the drivers, so that a driver mended meanwhile has led for its minute when they answer `retry`. A paused settings change of the pool fails at its pause step, whose undo lifts the pause at once, and `retry` pauses again; in Agent Substrate's upgrade a driver lost before the pause fails `node-agent`, with nothing paused, and the way on is to mend the team's driver and answer `retry` once it has led again for a minute: a `retry` before then fails again at once. After Agent Substrate's `pause` has merged, a driver lost holds `worker-pools` with every task's schedule paused, and after an hour `pause` fails: Tenir closes an open `worker-pools` pull request, the pause's undo lifts the pause, so the schedules go on, and the upgrade stays at its `pause` step while ops decide. `retry` pauses again and goes on from there once every team's driver has led for a minute: before then its pull request does not open, or does not merge, and nothing is paused; `leave` ends the upgrade at its pause, as [Upgrading](../guides/upgrading.md#undo) says. Nothing rolls without a leader for every team. An agent cannot be taken off yet, so for a team whose driver cannot be brought back the way out is to mend the driver. A platform with tasks alone has no driver, and nothing waits.

Closing a settings change's pull request declines it as a component's change is declined: the keeper records the decline in `changelog/<cluster>/settings-<component>-<hash>.yaml`, and while the plan still asks those values it opens no install, upgrade or removal, and no other settings change. Its status names the declined change, what waits on it and why: the door's install waits for the router to admit it, and the door's removal for the router to drop it, so that the router never lists an identity whose component is gone. A settings change still to open holds the plan the same way. Once the record no longer asks those values, as when the agent that asked them retires, the plan goes on. To take the decline back, ops remove that file from main in a pull request and reopen the closed one; the gate allows the removal of a declined entry to ops and to no one else. When a new release moves the component, the decline no longer holds the plan, and the component's upgrade brings the values the workloads ask; its pull request then says that ops declined them before, and names the decline's file.

A pull request that changes a value in `platform.yaml` is judged by the parameter's `change`. Under the charter `tenir init` writes, Tenir may change `rolloutTimeout`, a `platform-patch`, alone, and a change of `tenirImage`, a `platform-upgrade`, asks ops.

## How images are pinned and mirrored

### Where a pack's images come from

Every image a pack names is pinned by digest. Some are upstream's own published images, pinned as they are. The others Tenir builds from upstream's source, because upstream publishes no image for them:

| Images | Built by | From |
| --- | --- | --- |
| AX's server, task runner, CLI and runner layer | the `pack-ax` workflow | one AX commit, for `linux/amd64` and `linux/arm64` |
| Agent Substrate's installer | the `pack-substrate` workflow, from `packs/agent-substrate/installer/` | one Agent Substrate release tag, for `linux/amd64` and `linux/arm64` |

Each workflow publishes the images under `ghcr.io/tenir-dev/tenir-packs`, then pushes a branch that writes the commit or tag and the new digests into the pack's `pack.yaml`, and opens a pull request where the repository allows it. The AX workflow also copies upstream's manifests, licence and protos from the same commit into the pack. The `pack-export` workflow saves the images that packs pin as OCI layouts in a workflow artifact, for a machine that cannot read the registry.

### Pulling from the charter's mirror

By default, a cluster pulls each pack image from where the release pins it, under `ghcr.io/tenir-dev/tenir-packs` or upstream's own registry. When the charter names a mirror in `registry.mirror`, every pack image is pulled from there instead, under the same digest. A cluster then pulls only from the registry its owners chose, and its nodes need no credentials for Tenir's registry.

The copy keeps the image's last path segment, tag and digest, under the mirror's path. With `registry: { wraps: ghcr.io/acme/agents, mirror: ghcr.io/acme/mirror, pushSecret: acme-registry-push }`:

```text
ghcr.io/tenir-dev/tenir-packs/ax-server:28c414720e32@sha256:72c1442f497ddf1d1f6ebccc44996706337d5555ee402d46a99b8be3fee25c53
  is pulled as
ghcr.io/acme/mirror/ax-server:28c414720e32@sha256:72c1442f497ddf1d1f6ebccc44996706337d5555ee402d46a99b8be3fee25c53
```

This applies to `{{ images.<name> }}` in templates, to the images the renderer pins in upstream files, and to the runner layer the wrap Jobs append. The older `mustReuse.registry` still works and means what it did: one registry that is the mirror as well as where wrapped images go.

Copying the images in is your step, not Tenir's, and they must be in the mirror before the components that use them are built. `tenir render --copies` prints the copies a cluster's components need, as `from to` on each line:

```bash
tenir render --dir . --cluster lab --copies
```

`tenir copy-images --to <mirror>` copies every image the release runs, Tenir's own included, with your Docker credentials, by digest; a second run copies nothing. Any other tool that copies by digest does the same. Before an upgrade, the keeper opens no move of a component until the mirror holds every image the plan pins, and `tenir status` names those missing. Without a mirror, the keeper waits for no copy. [How the upstream projects behave](upstream.md#private-images-on-kind) says why, on kind, the mirror must be one that workers can read without signing in.

## How a step is checked and undone

For each step of a component's change, the keeper:

1. **Opens a pull request** with the step's files, the component's change in `platform.yaml`, and the changelog entry.
2. **Waits for the gate.** `tenir verify` judges the step by its class and undo kind, against the charter. The keeper merges the pull request once the gate's check passes: at once when the charter lets Tenir act alone, or after the crew it names approves. A step whose undo is `none` always waits for ops.
3. **Waits for the GitOps engine** to report the merged revision synced and healthy, or synced alone for the removal of a component in `serving/`. If it has not within 30 minutes of the merge, the `applied` check fails. The time runs from the merge however long the step waited for an approval, and from the step's start only when the Git host knows of no merge of its pull request.
4. **Carries out the step's action**, if it has one. An action that is not done yet keeps the step waiting.
5. **Runs the step's checks.** Each is passed, failed or unknown. While any is unknown and none has failed, the keeper waits and looks again on the next tick.
6. **Records the evidence** of every check in the changelog entry, and opens the next step, or the pull request that ends the change.

When a check fails, the keeper records the failure, opens a decision for ops with two options, retry the step or leave the component as it is ([a removal in `serving/`](#the-packs-tenir-ships) has other words), and undoes the step by its undo kind:

| Undo | Phase | What happens |
| --- | --- | --- |
| `revert` | install | The component leaves `platform.yaml`, and its files go. |
| `revert` | upgrade, every step `revert` | The whole upgrade goes back: every file under `platform/<cluster>/` returns to the commit the change began from, as it was committed there. The gate accepts this pull request by comparing it with that commit, byte for byte. No pack of this release has such an upgrade. |
| `revert` | upgrade, `byCurrent` step | The component returns to its entry where the move began, which the release it is at renders. |
| `revert` | remove | The removal stops, and the component stays as it was. |
| any other case | | The change stays at the failed step in `platform.yaml`, the cluster stays as it is, and ops decide. This covers every `restore` and `none` step. |

When the change stays at the failed step and ops answer `retry`, the step runs again. With [`Force=true,Replace=true`](#what-the-renderer-writes) and `ApplyOutOfSyncOnly=true`, Argo CD runs a Job only when it creates it, so rendering the same Job again would change nothing. The keeper sets `rerun` on the change in a first pull request: the renderer then leaves the step's Jobs out of its files, after patches, and Argo CD deletes them. Once Argo CD has applied that commit, a second pull request clears `rerun` and starts the step's next try in the changelog entry: the Jobs come back byte for byte as they were, Argo CD creates them, and they run anew. Since their bytes are the same as before, no later commit runs them again. The gate judges a change of `rerun` by the step, as it judges a move to the step. A step that renders no Job skips the first pull request. Each failed try has its own decision, `<entry>-<step>-check` for the first and `<entry>-<step>-check-<n>` for try `n`.

When a model is configured, the engine may also propose a local patch for the failed step, which the keeper opens as a separate pull request for ops to review and never merges.

A step that claims `revert` must really be undone by a revert. A step whose undo needs a backup is `restore`, and an earlier step must take that backup, as Agent Substrate's `backup` step does before its API server moves, and AX's `backup-database` step before its database and its server move.

### Backing up a database

The Agent Substrate and AX packs back their PostgreSQL up the same way: a step with the action `backup-database`, which renders `upgrade-backup.yaml`, and whose check is that its Job has completed. The step and every step after it are undone by `restore`. The Job's first container runs `pg_dump --format=custom` in the database's pod, through `kubectl exec` and PostgreSQL's local socket, which needs no password. Its second copies the dump, with `kubectl cp`, onto a volume of its own. That volume is marked `Prune=false` and `IgnoreExtraneous`, so it stays after the upgrade, when the record no longer renders it, and Argo CD does not count it out of sync. Ops delete it. The Job's account may only read the database's pod and run a command in it. The Job is not tried again (`backoffLimit: 0`): a dump must hold the database as it was before the move.

| | Agent Substrate | AX |
| --- | --- | --- |
| Step | `backup`, after `worker-pools` and before `api-server` | `backup-database`, after `pause` and before `database` and `server` |
| Job | `agent-substrate-upgrade-backup` in `ate-system` | `ax-upgrade-backup` in AX's `namespace` |
| Database | user `postgres`, database `atepg`, in the pod `postgres-0` | user `ax`, AX's superuser, database `ax`, in the pod `ax-postgres-0` |
| Volume | `agent-substrate-backup`, 1Gi, from the default StorageClass | `ax-backup`, as large as `databaseSize`, from `storageClass` |
| Dump | `/backup/atepg-before-<version>.dump` | `/backup/ax-before-<commit>.dump` |

Both run the image `kubectl`, which each pack lists under `images` with the same pin. AX's volume is as large as its database's, since the dump is first written on the database's own volume.

## How a pack change is proven

### What stops a pack from loading

The packs are checked whenever Tenir loads them: in the tests, and in every `tenir` command that uses them. Any of these stops them, with the file and the field's path:

- an unknown field, or a value of the wrong type;
- a `name` that differs from the directory's;
- a `pin` with both `release` and `commit`, or neither; a commit that is not 7 to 40 hexadecimal digits; an empty release;
- a `needs` entry that names the pack itself, is empty, or names a pack the release does not carry;
- a requirement whose `id` is listed twice or whose `source` is empty; a `kubernetes` range whose `min` is above its `max`; an empty `apiResources`, `featureGates` or `nodeArchitecture`; a kernel backport that is not older than `min`; a `room` of zero, or a `largestPod` with no name or that asks more than its `room`;
- an image without a digest;
- a parameter whose name is empty or listed twice, or that has no `change`;
- a check `id` listed twice;
- a step `id` listed twice in one phase, a step that names a check the pack does not have, or a `renders` path that is empty, absolute or contains `..`;
- a file under `templates/` or `upstream/` in a directory with no `pack.yaml`.

### What stops a pack from rendering

These show only when a record is rendered, and fail the gate:

- a file a step renders that does not exist;
- a template error, such as an undefined value;
- a document that is not a Kubernetes object with `apiVersion`, `kind` and `metadata.name`;
- a parameter with no value and no default, a value for a parameter the pack does not have, or a text value that could write YAML;
- a component at a version the pack does not pin;
- a local patch that matches no object, or more than one.

### The tests

The tests in `crates/tenir-packs/tests/` render the shipped packs against fixture records under `fixtures/packs/`, and the renderer against small fixture packs under `fixtures/render/packs/`:

| Test file | What it shows |
| --- | --- |
| `packs.rs` | Snapshots of what each shipped pack renders, for cases such as Agent Substrate on kind, with the settings a charter passes on, on GCS with settings alone, and with a charter of 0.8.0 or 0.8.1's bucket, the worker pool at three sizes, AX from the charter's registry, Argo CD's projects, and a first build's waves, with the `WorkerPool`'s dry-run mark and `tenir-system`'s retry limit, which the build's end takes out. Besides the snapshots: steps render in order with rising sync waves, every image is pinned by digest, Argo CD's objects get their namespace, the copies list each image once, pack images come from the charter's mirror alone, the keeper reads only the webhook Secrets the charter names, the keeper and Tenir's service accounts use the registry Secrets the charter names, and AX reads Secrets only in its own namespace and the runs namespaces. |
| `models.rs` | The packs for models. cert-manager and KServe: every image their manifests name is pinned by digest, in arguments and settings too, and comes from the charter's mirror when it names one; each webhook is proven before what it admits; the kinds too large for a client-side apply are applied by the server; KServe's controller gets no right that upstream's manifest does not give it, and writes a model's objects only in the namespaces that hold models. The door: a snapshot of its files, which CI's job `door` runs Envoy on, objects that Kubernetes accepts, one name in the renderer, the pack and the certificate, and that only the routes move with a model. |
| `prometheus.rs` | The pack for the models' numbers: a snapshot of it with two teams' models and the door. It reads and reaches only the namespaces of the platform's models, has no job without a namespace, finds the same pods as the jobs above, gets no right for the whole cluster, lets in the keeper, and KEDA's operator once there is one, and keeps the series and labels that a judgment needs. |
| `keda.rs` | The pack that scales models: two programs and no webhook, restricted pods with pinned images, the namespaces they watch with and without models, every right of their account, and who reaches them. |
| `placed_models.rs` | A placed model: snapshots of the smallest one and of two versions at once beside a second model; every object held to its Kubernetes type or to the schema that the `kserve` pack installs; the names and ports that the door calls; GPUs, quota, policies, both ways of fetching, and what is refused with its reason. |
| `model_fetch.rs` | How a model's files get into their volume: a version that is fetched has no server and no router, and the door says that its files are fetched; a snapshot of the Job, and the folders it keeps; the size of the volume; the keeper's right and what its pods reach. The rules of the guard are evaluated: they admit that Job, and refuse it with any one field changed that would run something else. Every field that a Job can have in this version of Kubernetes is held by the guard, or listed with the reason that it does no harm. |
| `model_proof.rs` | The Jobs that prove a version: snapshots of one, and of the container that fetches a tokenizer; the one token that its pod holds and which container has it, its room in the quota, what it reaches, and that nothing in the record finds its pods or uses its account; what the load generator's container runs, its shell and its Python, with a stand-in for inference-perf: classes that are ready at different times begin together, and one that dies or is never ready holds up no other. That needs `python3` 3.11 or later, without which those tests fail in CI and are skipped elsewhere. The rules of the guard are evaluated as those on a fetch are, and every Job of the keeper's has one guard. |
| `model_proof_load.rs` | What a proof sends: for short and long promises, a class that promises nothing and a conversation, the requests, the time and the GPU-hours of each stage, in one table; which class is left out and why; the configuration that inference-perf gets; and that what a proof is of changes with every setting of the version and with every class. |
| `model_restarts.rs` | Which models a change of the charter restarts: each field of the charter is changed, the models are rendered before and after, and the gate names those whose servers changed, and no other. |
| `prometheus_reach.rs` | The models, their door and the `prometheus` pack together: every pod that it scrapes lets it in on that port, the cluster's own comes before it where the charter names one, and without either nothing names one. |
| `classes.rs` | Every parameter of every shipped pack has a `change`, and removing one stops the packs from loading. |
| `render.rs` | The renderer's rules: an install renders its steps so far, a removal keeps the install's files and adds its own, an upgrade renders at the target, the same input gives the same bytes, every error names its file, and a patch names one object. |
| `upgrade_together.rs` | In a release that moves several components, one whose turn has not come keeps its files, every step renders and passes the gate, an undo brings back what was there, and no version comes in that neither the release pins nor the record runs. |
| `upgrade.rs` | During an upgrade, a file stays as committed until its step and moves there; the gate holds a file the upgrade has not reached; the pools roll at Agent Substrate's `worker-pools` step; every move, a patch's too, backs the database up at the `backup` step; a step marked `minorOnly` is left out of a patch. |
| `revert.rs` | A revert to where the change began is judged by being that commit's tree, and a revert that differs by one file, or names no commit, is not one. |

The pack index's own tests check that the shipped packs load, that the binary carries every pack file under `packs/`, and that the `tenir` pack's pin is the release's version.

Run them with:

```bash
cargo test -p tenir-packs
```

When a change alters what a pack renders, the snapshot tests fail and show the difference. Review it line by line, accept it with `cargo insta review`, and commit the new snapshot with the change.

### The gate's cases

The cases under `fixtures/gate/` show how the gate judges a change, including changes that depend on a pack's classes: a removal's first step that cannot be undone (`a-removal-s-first-step`), Tenir changing the image AX's Jobs run (`tenir-changes-the-image-jobs-run`), and a parameter's value that tries to write YAML (`a-value-writes-yaml`). Add a case when a pack change alters a step's or a parameter's class or undo.

### The end-to-end suite

The suite runs the keeper against a real kind cluster, through pull requests on a local Git host. The scenarios that exercise packs:

| Scenario | What it does with the packs |
| --- | --- |
| `build-from-empty` | Builds the platform from an empty cluster in the first build, one pull request for every install step of Argo CD, Agent Substrate, the worker pool and AX, and its end, with every step's evidence in one changelog entry, and ends in a passing canary task. |
| `build-fails-midway` | The first build with the suite's fault pack among its components, whose check never passes: no later step is checked, and the build is undone whole, Argo CD kept, with one decision for ops. |
| `upgrade` | Builds the platform with the AX pack of the previous Tenir release, kept under `suite/packs/previous/ax`, then upgrades AX to this release's commit through every step. |
| `substrate-upgrade` | Builds the platform with Agent Substrate and its workers at `v1.0.0`, as pinned under `suite/packs/previous`, then moves both to this release's version through every step. The scenario sees that the new API server and the install's Job came only after the backup, and that every worker runs the new image. |
| `fault-step` | Installs the suite's fault pack, whose check never passes, and shows the step reverted and one decision for ops. |
| `remove-tenir` | Removes Tenir and shows the next scheduled run succeed without it. |

```bash
suite/run.sh build-from-empty
```

A pull request that changes a pack says which scenarios it ran. [Testing](../contributing/testing.md) describes the suite in full.

## What Tenir does not do yet

- **No pack check command and no schema.** Tenir has no command that checks a pack directory on its own, and no JSON schema for `pack.yaml`. A contributor learns what is wrong from the loader's errors and the tests.
- **No packs from outside a release.** The keeper and the CLI use only the packs built into the binary. There is no option to load another.
- **`from` and version ranges are not read.** A parameter's `from`, and the range in `pin.needs`, are for readers.
- **No image copies by the keeper.** Ops copy pack images into the charter's mirror, with `tenir copy-images` or their own tool.
- **No restore.** A step whose undo is `restore` names what needs a backup, and the pack takes the backup, but Tenir does not restore it.
- **No resize after install.** The planner sizes the worker pool when it installs or upgrades it, and not when workloads change later.
- **A new kind of component needs code.** Which packs a workload needs is decided by the planner, in code, and actions are code in the keeper. A pack for a new kind of component, or a step that needs the keeper to do something new, comes with a change to the code and is discussed in an issue first.

## Related pages

- [Concepts](../concepts.md): packs, components, the record and the gate.
- [Architecture](../architecture.md): how a change flows from a pack's step to the cluster.
- [The record repository](record.md): `platform.yaml`, patches and the changelog that steps write.
- [Upgrading](../guides/upgrading.md): an upgrade as operators see it.
- [Decision record 0005](../adr/0005-one-release-one-set-of-pins.md): why packs ship inside a release.
