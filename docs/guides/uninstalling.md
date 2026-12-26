# Uninstalling Tenir

This guide takes Tenir off a cluster, says what stays and what stops, and then, if you want everything gone, takes you to an empty cluster. It is for ops: the people who installed Tenir and may delete namespaces and cluster roles.

Tenir keeps a cluster's agent platform; it does not run the work. So there are two steps, and the first is enough for most:

1. [Take Tenir off](#take-tenir-off). The platform it built stays, and the work goes on. You can put Tenir back at any time.
2. [Remove what stays](#remove-what-stays). This deletes the platform, its databases and the teams' work, and cannot be undone.

## Take Tenir off

On a cluster that `tenir onboard` set up:

```bash
tenir onboard down
```

On a machine that has onboarded several clusters, name the one in every `tenir onboard` command on this page: `tenir onboard down --cluster lab`, and `tenir onboard --cluster lab` to put Tenir back.

It asks first, unless you pass `--yes`, and goes through the context that onboarding was given. Then it says what was removed, what stays, whether what stays is ready, and what to do next:

```text
Tenir is off lab.
Removed: the keeper, with its namespace tenir-system and the Secrets in it; its rights on the cluster; Argo CD's applications and projects of the record; the Secret tenir-record-repository in argocd, with the key of Tenir's GitHub App.
Stays: Agent Substrate, AX, the workers and Argo CD, all ready. The registry and the record stay too. 1 scheduled task goes on as before.
Next: nothing needs doing. tenir onboard puts Tenir back. It gives the command that makes the registry's Secret tenir-registry-push again. To remove what stays too: https://github.com/tenir-dev/tenir/blob/main/docs/guides/uninstalling.md
```

Some things only Tenir can finish. When one of them is under way, `down` says so before it removes anything, with `--yes` too:

| What it finds | What happens without Tenir | To have it finished first |
| --- | --- | --- |
| The first build failed, and the pull request that undoes it has not merged | Nothing undoes the build: what it installed stays, half installed | Run `tenir onboard`, approve the pull request, and run `down` once it has merged |
| The first build is under way | It stops where it is. Nothing checks or undoes it | Run `tenir onboard` until the build is done |
| An upgrade, a removal or a change of settings is under way | It stops where it is. If it paused the scheduled tasks, they stay paused | Wait until `tenir status` no longer shows it |
| An agent is still being tried | It serves nobody | Wait until it serves |
| Something of the platform is not ready | Nothing repairs it | Find out why first |

No key of Tenir's GitHub App stays in the cluster. The Secret `tenir-record-repository` in `argocd`, which Argo CD read the record with, goes too, also when you made it yourself, as in [onboarding by hand](onboarding-by-hand.md#7-install-tenir-on-the-cluster). `tenir onboard` makes it again when it puts Tenir back. To rebuild without Tenir, `platform/<cluster>/REBUILD.md` in the record says how to make it. A Secret of that name for another repository is not Tenir's: it stays, and `down` says so.

You can take Tenir off all the same. `tenir onboard` later puts it back, and it goes on from there.

On a cluster that was set up by hand, or to see each command first, print the commands and run them yourself.

### Print the commands

`tenir install --uninstall` prints the commands for one cluster, in order, with the namespaces of the packs in the release you run. It prints only; nothing is deleted until you run them.

```bash
tenir install --cluster lab --uninstall --record <owner>/<record>
```

`--record` is your record on GitHub, or the address you gave when you installed Tenir. Without it, put your record in the third command yourself: until then, that command deletes nothing.

If Argo CD was on the cluster before Tenir, add `--gitops argo-cd`. The commands are the same; the notes on what stays then say that Argo CD stays as it was before Tenir.

```bash
tenir install --cluster lab --uninstall --record <owner>/<record> --gitops argo-cd
```

### Run them

Run the commands in order, with `kubectl` pointed at the cluster and an identity that may delete namespaces, cluster roles and cluster role bindings. The commands name no context: check which cluster `kubectl` points at first, with `kubectl config current-context`, or add `--context <your-context>` to each. For the cluster `lab` with Tenir 0.9.0's packs they are:

```bash
# 1. Argo CD stops applying the record.
kubectl -n argocd delete application tenir-system tenir-apps tenir-serving tenir-models tenir-services --ignore-not-found
kubectl -n argocd delete appproject tenir-system tenir-apps tenir-serving tenir-models tenir-services --ignore-not-found
if kubectl -n argocd get secret tenir-record-repository --ignore-not-found -o go-template='{{.data.url | base64decode}}' | grep -qixF -e 'https://github.com/<owner>/<record>' -e 'https://github.com/<owner>/<record>.git'; then kubectl -n argocd delete secret tenir-record-repository --ignore-not-found; fi
kubectl -n argocd delete rolebinding,role tenir-keeper-pin --ignore-not-found

# 2. The keeper, its settings, its Secrets and its accounts.
kubectl delete namespace tenir-system --ignore-not-found
kubectl delete clusterrolebinding,clusterrole tenir-reader --ignore-not-found
```

What each step deletes:

1. **Argo CD's applications for the record**, `tenir-system` and `tenir-apps`, and their projects. A platform with what models run on has `tenir-serving` too, and one that can serve a model `tenir-models`. One whose charter allows services has `tenir-services`. Argo CD then stops applying the record. The applications carry no finalizer, so deleting them leaves the objects they applied as they are. This step comes first: while Argo CD applies the record, it would put the keeper back. The command that starts with `if` deletes the Secret `tenir-record-repository`, which Argo CD read the record with and which holds the private key of Tenir's GitHub App. It does so only when the Secret's address is your record's: a Secret of that name for another repository stays. The last command deletes the Role and the RoleBinding `tenir-keeper-pin`, which let the keeper patch those applications.
2. **The keeper**: its namespace, `tenir-system`, with its Deployment, settings, Secrets and accounts. Then its cluster-wide reader, `tenir-reader`. The Secrets that you made in `tenir-system`, such as the registry's, go with that namespace, whether you run these commands or `tenir onboard down`: make them again before you put Tenir back. The copies of the pull Secret that you made in `tenir-door` and in each team's runs namespace for agents are in other namespaces and stay.

## What stays

- **The scheduled runs.** Each workload's CronJob stays in its team's runs namespace, `tenir-runs-<team>`, with the run driver's account and its access to AX. The run driver ships in Tenir's image, but it needs AX and Agent Substrate, not the keeper. To start a run by hand:

  ```bash
  kubectl -n tenir-runs-<team> create job <name>-now --from=cronjob/<name>
  ```

- **The platform**: Agent Substrate, AX, the worker pool and the credential provider's policy, as the record last rendered them.
- **The agents' parts, where a team has an agent placed.** They keep serving after the keeper is gone, as the scheduled runs do:
  - the door, in the namespace `tenir-door`: its Deployment `door` of two pods, its ConfigMap `door-config` with the routes, its Services `agents` and `door-status`, its service account, its disruption budget and its network policy. Callers inside the cluster reach the agents through it at `https://agents.tenir-door.svc/<team>/<agent>/`;
  - each team's session driver, in the team's runs namespace: the Deployment `session-driver` of two pods, its headless Service, account, Role, RoleBinding, disruption budget and network policy, its Lease `tenir-session-driver`, the team's scenario account `tenir-scenario` and trial account `tenir-trial`, the keeper's right to start an agent's trial there (the Role and RoleBinding `tenir-keeper-trial`), and one ConfigMap for each agent, labelled `tenir.dev/agent`, which holds the agent's file. For a team that has no task, Tenir also made the runs namespace itself and its quota `tenir-runs`;
  - for each team, the driver's reader in the worker pool's namespace (`tenir-workers` by default), the Role and RoleBinding `tenir-session-driver-<team>`, and, cluster-wide, the guard on the keeper's right to start a trial, the ValidatingAdmissionPolicy and its binding `tenir-keeper-trial-<team>`;
  - each team's atespace in Agent Substrate, with its access policy and the actors of the agents' sessions.

  The door and the drivers need Agent Substrate and the worker pool, not the keeper. An agent whose entry is still marked `trying: true` stays as it is: its driver refuses every caller but the team's trial account. Argo CD no longer applies the record, so a change to an agent that is merged after the keeper is gone does not reach them.

  Nothing watches them any more: every check the keeper made where agents serve stops with it, such as whether the door holds its routes and can fetch each issuer's keys, and whether Agent Substrate's access policies and egress gateway are as the record wants. One of them needs your hand: the egress gateway, the Deployment `atenet-egress` in `ate-system`, trusts the authority of the door's certificate as it was when its pods started, so after that authority is rotated an agent's call to the door fails until the gateway restarts. The keeper's check named the pod to restart; without it, restart the gateway yourself after a rotation, with `kubectl -n ate-system rollout restart deployment atenet-egress`.
- **The models' parts, where the platform has KServe.** No release of Tenir sets a model up yet. On a platform that has them, the models that serve go on serving: see [the models that stay](#the-models-that-stay).
- **The services' parts, where a team has a service placed.** No release of Tenir runs a service yet. On a platform that has them, these stay in each `tenir-services-<team>`: every service's copies and what scales them, its addresses, its network policies, and the CronJob `<name>-check`, which goes on checking it. The services keep answering their callers, and nobody reads what the checks find. The keeper's right to start a proof there stays too, the Role `tenir-keeper-services` and its RoleBinding, with the cluster-wide ValidatingAdmissionPolicy and binding `tenir-keeper-services-<team>` that hold it to those proofs. Remove the right first, and the policy after it:

  ```bash
  kubectl -n tenir-services-<team> delete rolebinding,role tenir-keeper-services
  kubectl delete validatingadmissionpolicybinding,validatingadmissionpolicy tenir-keeper-services-<team>
  ```

- **One cluster-wide grant.** The ClusterRoleBinding `tenir-agent-substrate-installer` binds `cluster-admin` to the service account `agent-substrate-installer` in the namespace `tenir-install`. Agent Substrate's install and upgrade Jobs run under it, and it does not go when they end. Delete it, and the `tenir-install` namespace, once nothing will install or upgrade Agent Substrate again:

  ```bash
  kubectl delete namespace tenir-install
  kubectl delete clusterrolebinding tenir-agent-substrate-installer
  ```

- **Argo CD.** When Tenir installed it, because the cluster had none, it stays in `argocd` and no longer applies the record. When Argo CD was there before Tenir, it stays as it was.
- **Grants the platform gave the keeper's account**: the Role and RoleBinding `tenir-keeper-egress-log` in Agent Substrate's namespace, and the trial access `tenir-trial` in the worker pool's namespace. They name an account that no longer exists.
- **The record repository.** `platform/<cluster>/REBUILD.md` lists the commands that rebuild the platform on an empty cluster with `kubectl` alone, without Tenir.

### The models that stay

A model that serves needs nothing of the keeper. Its servers and its router stay in `tenir-models-<team>`, with the volume of its files. The door that its callers go through stays in `tenir-models`, with its routes, its certificate and the list of who may call. A pod that is deleted, or whose node is lost, comes back by itself. These run what the models run on, and stay too: KServe in `kserve`, and the cert-manager in `cert-manager`, the Prometheus in `tenir-prometheus` and the KEDA in `keda` that Tenir installed.

**Look at `tenir status` before you take Tenir off.** Only the keeper ends what it has begun with a model:

| What the status says of a model | What happens without Tenir |
| --- | --- |
| Its files are being fetched | The fetch ends, and no server starts |
| It is being proven | It holds its GPUs, and nobody is ever let in |
| Its callers move to a new version | The calls stay split as they are. Both versions hold their GPUs |

Wait until it serves, or retire it with `tenir retire <team>/<model>` and wait until it is gone.

**What is yours from then on:**

- **The GPUs.** A model holds its GPUs until somebody takes it away. To see which:

  ```bash
  kubectl get llminferenceservices.serving.kserve.io --all-namespaces
  ```

  To give one another number of copies, where no `ScaledObject` of the same name is beside it:

  ```bash
  kubectl -n tenir-models-<team> patch llminferenceservices.serving.kserve.io <model>-<version> --type merge -p '{"spec":{"replicas":1}}'
  ```

  Where one is, KEDA sets the number, between the `minReplicaCount` and the `maxReplicaCount` in it.
- **The door's certificate.** It is good for 90 days, and cert-manager makes a new one 30 days before its end. So cert-manager has to stay. This shows until when the last one is good:

  ```bash
  kubectl -n tenir-models get certificates.cert-manager.io door-serving -o jsonpath='{.status.notAfter}'
  ```

- **The volume.** Each server reads its files from `<model>-checkpoints` when it starts. Nobody fetches them again: if the volume is lost, `platform/<cluster>/REBUILD.md` in the record has the command that does.
- **The images.** A pod on a new node pulls them again. Keep Tenir's own image, which the door runs, the images in your mirror if the charter names one, and the pull Secrets in `tenir-models` and each `tenir-models-<team>`.

Who may call a model, and what it runs, no longer changes. Put Tenir back for that.

**Rights that nobody holds any more.** The keeper could read logs and start the Jobs that fetch and prove, in each team's namespace of models. The account is gone, and the rights are still written down. Remove them first, and the policies that guard them after, so that a right is never there without its guard:

```bash
kubectl -n tenir-models-<team> delete rolebinding,role tenir-keeper-fetch tenir-keeper-proof tenir-keeper-logs --ignore-not-found
kubectl delete validatingadmissionpolicybinding,validatingadmissionpolicy tenir-keeper-fetch-<team> tenir-keeper-proof-<team> --ignore-not-found
```

The models keep serving.

## Taking the agents off

To take off the agents alone, and keep the scheduled runs. To remove everything, go to [Remove what stays](#remove-what-stays) instead.

Do this after Tenir is off: while Argo CD applies the record, it puts these objects back. And do it only when no caller needs the agents: the door stops answering them. Take the door first, then each team's driver.

```bash
kubectl delete namespace tenir-door
```

That removes the door and the copy of the pull Secret that you made there. Each door pod drains as it stops: it tells its callers' connections to move on and waits for the requests it holds, at least 10 seconds and at most 315, and a request still in flight at 315 seconds is cut. With both pods going, no other pod takes a caller's next request, so callers are refused until a door is back. The sessions themselves are not deleted: they stay in Agent Substrate with their kept files, as the paragraph on Agent Substrate below says. For each team that had an agent, in its runs namespace:

```bash
kubectl -n tenir-runs-<team> delete deployment,service,networkpolicy,poddisruptionbudget,role,rolebinding,serviceaccount session-driver
kubectl -n tenir-runs-<team> delete lease tenir-session-driver
kubectl -n tenir-runs-<team> delete configmap -l tenir.dev/agent
kubectl -n tenir-runs-<team> delete serviceaccount tenir-scenario tenir-trial
kubectl -n tenir-runs-<team> delete rolebinding,role tenir-keeper-trial
kubectl delete validatingadmissionpolicybinding,validatingadmissionpolicy tenir-keeper-trial-<team>
kubectl -n tenir-workers delete rolebinding,role tenir-session-driver-<team>
```

The last command names the worker pool's namespace by the `worker-pool` pack's default, `tenir-workers`: use yours if the platform gives the pack another.

The runs namespace stays. It still holds any credential of the team that ops made there, its copy of the pull Secret and its quota `tenir-runs`, which still counts room for the driver's three pods. It also keeps the label that lets its pods reach Agent Substrate's API. Take the label off:

```bash
kubectl label namespace tenir-runs-<team> ate.dev/api-access-
```

Delete the namespace itself only when the team has no scheduled run and you no longer need its credentials.

Tenir prints no command for what Agent Substrate holds. The team's atespace and the actors of the agents' sessions stay until you remove them there or remove Agent Substrate. Agent Substrate's router still admits the door's identity, `spiffe://cluster.local/ns/tenir-door/sa/door`, and each team's atespace still makes the account `session-driver` of the team's runs namespace its editor. Until you change that in Agent Substrate or remove it, let nobody make a namespace `tenir-door`, or an account `session-driver` in a runs namespace.

## Taking a model off

To take one model away without Tenir, and keep the others. Do it after Tenir is off: while Argo CD applies the record, it puts the model back. With Tenir there, use `tenir retire` instead.

The model's callers get an error from then on. The door does not tell them that the model was retired, since only Tenir writes that.

1. What scales it, if there is anything, while KEDA still runs:

   ```bash
   kubectl -n tenir-models-<team> delete scaledobjects.keda.sh -l tenir.dev/model=<model> --timeout=60s
   ```

   "The server doesn't have a resource type" means that the cluster has no KEDA, and nothing to delete.

2. Its servers, while KServe still runs. This gives the GPUs back:

   ```bash
   kubectl -n tenir-models-<team> delete llminferenceservices.serving.kserve.io -l tenir.dev/model=<model> --timeout=60s
   ```

   A server ends the answers that it has begun first, for up to ten minutes. This shows what still runs:

   ```bash
   kubectl -n tenir-models-<team> get pods
   ```

3. Its router, and what is around both:

   ```bash
   kubectl -n tenir-models-<team> delete job,deployment,service,serviceaccount,rolebinding,role,networkpolicy,poddisruptionbudget,inferenceobjectives.llm-d.ai,inferencepools.inference.networking.k8s.io -l tenir.dev/model=<model>
   ```

4. The volume with its files. **This deletes them**, unless its class keeps the disk. It waits until the last pod that uses it is gone:

   ```bash
   kubectl -n tenir-models-<team> delete persistentvolumeclaim <model>-checkpoints --ignore-not-found
   ```

If the first or the second command times out, [let go of it yourself](#when-a-model-does-not-go).

### When a model does not go

Two kinds are held by a finalizer until their controller lets go of them: a `ScaledObject` by KEDA, and an `LLMInferenceService` by KServe. If the controller is gone, or has lost its rights in the namespace, they stay for ever, and so does their namespace.

A `ScaledObject`:

```bash
kubectl -n tenir-models-<team> patch scaledobjects.keda.sh <name> --type merge -p '{"metadata":{"finalizers":null}}'
```

An `LLMInferenceService`:

```bash
kubectl -n tenir-models-<team> patch llminferenceservices.serving.kserve.io <name> --type merge -p '{"metadata":{"finalizers":null}}'
```

The API server asks KServe's webhook about that change, and refuses it when KServe is gone. Then delete the webhook's configuration first, only if KServe is not to come back:

```bash
kubectl delete mutatingwebhookconfiguration,validatingwebhookconfiguration llminferenceservice.serving.kserve.io --ignore-not-found
```

## Remove what stays

This empties the cluster of everything Tenir brought. **It deletes data for good**: read the next section before the first command. Do it only once [Tenir is off](#take-tenir-off): while Argo CD applies the record, it puts back what you delete.

### What holds data

| Where | What it holds | Deleted with |
| --- | --- | --- |
| The volume claim `data-postgres-0` in `ate-system`, 500Gi unless the charter sets another size | Agent Substrate's database: the agents' sessions and which snapshot is whose | The namespace `ate-system` |
| The volume claim `data-ax-postgres-0` in `ax-system`, 10Gi | AX's database: the tasks and their history | The namespace `ax-system` |
| The volume claim `data-prometheus-0` in `tenir-prometheus`, 10Gi, where the platform has KServe | 15 days of the numbers that models are judged by | The namespace `tenir-prometheus` |
| The volume claims `<model>-checkpoints` in each `tenir-models-<team>`, where the charter names `checkpoints.storageClass` | The files of the team's models, which can be fetched again as long as their source has them | The team's namespace |
| The Secrets in `cert-manager`, where Tenir installed it | The private keys of every `ClusterIssuer`, yours too | The namespace `cert-manager` |
| The Secrets in each `tenir-runs-<team>` and `tenir-services-<team>` | The team's credentials, which you made there | The team's namespace |
| `/var/lib/ate` on each node | Agent Substrate's cache of images, and its working files | The node itself |
| Your snapshot bucket | What the agents' sessions kept. Without the database, nothing finds its way in it | Nothing here. You delete it |
| Your registry | The images Tenir built and pushed | Nothing here. You delete them |
| The record repository | What the platform was, and each change with its evidence | Nothing here. Keep it, to rebuild from |

To keep a database, back it up before you go on. To see whether the disks go with their claims:

```bash
kubectl get pv -o custom-columns=CLAIM:.spec.claimRef.namespace,NAME:.spec.claimRef.name,SIZE:.spec.capacity.storage,ON-DELETE:.spec.persistentVolumeReclaimPolicy,VOLUME:.metadata.name
```

`Delete` means that the disk is deleted with its claim. `Retain` means that it stays, with its data: note its name.

### The commands

Check which cluster `kubectl` points at, with `kubectl config current-context`: these commands name none. Then run them in this order. Each waits until what it deletes is gone. "Not found", and "the server doesn't have a resource type", mean that a thing was not there, as after a build that stopped part way.

1. What scales each team's models, where the cluster has KEDA, whoever installed it, and then the models. KEDA and KServe must still run here, and the teams' namespaces must still be there: only KEDA lets go of a `ScaledObject`, and only KServe of a model, each by a right that it has in each of them.

   ```bash
   for team in $(kubectl get namespace -l app.kubernetes.io/managed-by=tenir,tenir.dev/team -o name | grep '/tenir-models-'); do kubectl -n "${team#*/}" delete scaledobjects.keda.sh --all --timeout=60s; done
   for team in $(kubectl get namespace -l app.kubernetes.io/managed-by=tenir,tenir.dev/team -o name | grep '/tenir-models-'); do kubectl -n "${team#*/}" delete llminferenceservices.serving.kserve.io --all --timeout=60s; done
   ```

   If one times out, its controller does not run or has lost that right. [Let go of it yourself](#when-a-model-does-not-go) before the next step, or its namespace never ends.

2. The agents' door, and each team's namespaces, with its schedules, runs, models, services and credentials:

   ```bash
   kubectl delete namespace tenir-door --ignore-not-found
   kubectl delete namespace -l app.kubernetes.io/managed-by=tenir,tenir.dev/team
   for policy in $(kubectl get validatingadmissionpolicybinding,validatingadmissionpolicy -o name | grep -E '/tenir-keeper-(trial|fetch|proof|services)-'); do kubectl delete "$policy"; done
   ```

3. What serves models, only if there is a namespace `kserve` that Tenir made: no release of Tenir makes one yet. First the models' door and Prometheus, with its numbers. Then see whether anyone still has a model on KServe:

   ```bash
   kubectl delete namespace tenir-models tenir-prometheus --ignore-not-found
   kubectl delete clusterrole tenir-prometheus-models --ignore-not-found
   kubectl get llminferenceservices.serving.kserve.io --all-namespaces
   ```

   If the last command lists a model, keep KServe or delete the model first. KServe's controller must still run for that, and for the first command here: only it lets go of the models and of their settings. If nothing is listed, delete KServe:

   ```bash
   kubectl -n kserve delete llminferenceserviceconfigs.serving.kserve.io --all --timeout=60s
   kubectl delete namespace kserve --ignore-not-found
   kubectl delete mutatingwebhookconfiguration,validatingwebhookconfiguration llminferenceservice.serving.kserve.io llminferenceserviceconfig.serving.kserve.io --ignore-not-found
   kubectl delete crd llminferenceservices.serving.kserve.io llminferenceserviceconfigs.serving.kserve.io --ignore-not-found
   kubectl delete clusterrolebinding,clusterrole llmisvc-manager-rolebinding kserve-llmisvc-manager-role tenir-kserve-models --ignore-not-found
   ```

   Two more kinds came with KServe, unless the cluster had its own, as GKE has the first. Delete them only if nothing else uses them:

   ```bash
   kubectl delete crd inferencepools.inference.networking.k8s.io inferenceobjectives.llm-d.ai --ignore-not-found
   ```

4. KEDA, only if Tenir installed it: the first command then shows the label `app.kubernetes.io/managed-by=tenir`. The second lists everything of KEDA's kinds, whoever made it:

   ```bash
   kubectl get namespace keda --show-labels
   kubectl get scaledobjects.keda.sh,scaledjobs.keda.sh,triggerauthentications.keda.sh,clustertriggerauthentications.keda.sh,cloudeventsources.eventing.keda.sh,clustercloudeventsources.eventing.keda.sh --all-namespaces
   ```

   If it lists something that somebody needs, keep KEDA. Delete the rest now, while KEDA runs, with `--timeout=60s`, and let go of one that times out as in step 1: without KEDA, nothing else does, and its kind is never gone. If nothing is listed, delete KEDA, its APIService first: Kubernetes ends the deletion of no namespace while an API that it lists does not answer.

   ```bash
   kubectl delete apiservice v1beta1.external.metrics.k8s.io --ignore-not-found
   kubectl delete namespace keda --ignore-not-found
   kubectl -n kube-system delete rolebinding keda-auth-reader --ignore-not-found
   kubectl delete clusterrolebinding,clusterrole keda-hpa-controller-external-metrics keda-operator keda-system-auth-delegator keda-external-metrics-reader tenir-keda-models --ignore-not-found
   kubectl delete crd scaledobjects.keda.sh scaledjobs.keda.sh triggerauthentications.keda.sh clustertriggerauthentications.keda.sh cloudeventsources.eventing.keda.sh clustercloudeventsources.eventing.keda.sh --ignore-not-found
   ```

   If Tenir removed its KEDA before, only the kinds are left. Look with the second command, and delete them with the last one.

5. cert-manager, only if Tenir installed it, as a component `cert-manager` in the record's `platform/<cluster>/platform.yaml` shows, and nothing else uses it. This lists what does:

   ```bash
   kubectl get certificates.cert-manager.io,issuers.cert-manager.io,clusterissuers.cert-manager.io --all-namespaces
   ```

   If that lists nothing, delete cert-manager:

   ```bash
   kubectl delete namespace cert-manager --ignore-not-found
   kubectl delete mutatingwebhookconfiguration,validatingwebhookconfiguration cert-manager-webhook --ignore-not-found
   kubectl delete crd certificaterequests.cert-manager.io certificates.cert-manager.io challenges.acme.cert-manager.io clusterissuers.cert-manager.io issuers.cert-manager.io orders.acme.cert-manager.io --ignore-not-found
   kubectl delete clusterrolebinding,clusterrole cert-manager-cainjector cert-manager-controller-issuers cert-manager-controller-clusterissuers cert-manager-controller-certificates cert-manager-controller-orders cert-manager-controller-challenges cert-manager-controller-ingress-shim cert-manager-controller-approve:cert-manager-io cert-manager-controller-certificatesigningrequests cert-manager-webhook:subjectaccessreviews cert-manager-cluster-view cert-manager-view cert-manager-edit --ignore-not-found
   kubectl -n kube-system delete rolebinding,role cert-manager-cainjector:leaderelection cert-manager:leaderelection --ignore-not-found
   ```

6. The installer of Agent Substrate, so that no Job of it puts anything back:

   ```bash
   kubectl delete namespace tenir-install --ignore-not-found
   kubectl delete clusterrolebinding tenir-agent-substrate-installer --ignore-not-found
   ```

7. The workers, then their settings. Agent Substrate's controller must still run here: only it lets go of the settings.

   ```bash
   kubectl delete namespace tenir-workers --ignore-not-found
   kubectl delete sandboxconfigs.ate.dev --all --timeout=60s
   ```

   If the second command times out, the controller is not running, as after a build that failed. Let go of the settings yourself:

   ```bash
   kubectl patch sandboxconfigs.ate.dev gvisor-default --type merge -p '{"metadata":{"finalizers":null}}'
   ```

8. AX, with its database:

   ```bash
   kubectl delete namespace ax-system --ignore-not-found
   ```

9. Agent Substrate, with its database:

   ```bash
   kubectl delete namespace ate-system podcertificate-controller-system --ignore-not-found
   kubectl delete crd workerpools.ate.dev sandboxconfigs.ate.dev csidriverconfigs.ate.dev --ignore-not-found
   kubectl delete validatingadmissionpolicybinding,validatingadmissionpolicy sandboxconfig-assets --ignore-not-found
   kubectl delete clusterrolebinding,clusterrole ate-api-server ate-controller atelet podcert-ate-dev-signer k8s-credential-provider-secret-reader --ignore-not-found
   kubectl delete clustertrustbundle podidentity.podcert.ate.dev:identity:primary-bundle servicedns.podcert.ate.dev:identity:primary-bundle postgres.podcert.ate.dev:identity:primary-bundle egress-mitm.ate.dev:mitm:primary-bundle --ignore-not-found
   ```

10. Argo CD, only if Tenir installed it and nothing else uses it: every application that it applies stops being applied, yours too. This lists what it still applies:

    ```bash
    kubectl get applications.argoproj.io --all-namespaces
    ```

    If that lists nothing, delete Argo CD:

    ```bash
    kubectl delete namespace argocd --ignore-not-found
    kubectl delete crd applications.argoproj.io applicationsets.argoproj.io appprojects.argoproj.io --ignore-not-found
    kubectl delete clusterrolebinding,clusterrole argocd-application-controller argocd-applicationset-controller argocd-server --ignore-not-found
    ```

11. Check. Both commands print nothing once it is all gone:

    ```bash
    kubectl get namespace,crd,clusterrole,clusterrolebinding,validatingadmissionpolicy,validatingadmissionpolicybinding,mutatingwebhookconfiguration,validatingwebhookconfiguration -o name | grep -E 'tenir|keda|kserve|llmisvc|llm-d|ate[.-](system|dev)|ate-api-server|ate-controller|atelet|ax-system|podcert|sandboxconfig|k8s-credential-provider'
    kubectl get clustertrustbundle -o name | grep 'ate.dev'
    ```

The names are the packs' own. If `platform.yaml` gives a component another `namespace`, use that one.

### What a cloud goes on billing for

Deleting a claim, or even the cluster, does not always stop the bill. Look for these in your cloud's console or its command line:

- **Disks.** A volume whose reclaim policy is `Retain` leaves its disk behind: `kubectl get pv` still lists it, as `Released`, and you delete the disk itself in your cloud. Deleting the cluster before its claims can leave disks too, since what deletes them goes with the cluster. So delete the claims first, as above, and give a disk with `Delete` a minute to go. Then look for disks that no machine uses.
- **The snapshot bucket**, by what it holds.
- **The registry**, by the images it holds.
- **The machines.** An empty cluster costs what it did, until you make it smaller or delete it.

On GitHub, delete the two apps, Tenir's and `tenir-verify`, in your account's or organisation's settings once nothing uses them. On your machine, `~/.config/tenir/` holds their keys, your sign-in and what onboarding chose.

### Bring the platform back from the record

The record says what the platform was. `platform/<cluster>/REBUILD.md` in it says what an empty cluster needs, then lists the `kubectl` commands that build the same components on it, at the same versions, without Tenir. Argo CD is one of them: once you make the Secret that lets it read the record, as `REBUILD.md` shows, it brings back the teams' namespaces and their scheduled tasks.

It does not bring back what was never in Git: the databases, the sessions, the runs' history and the Secrets. Make the Secrets again yourself: the snapshot store's in `ate-system` before Agent Substrate, and each team's credentials in its `tenir-runs-<team>` and `tenir-services-<team>`.

Models come back with their addresses, their callers and their promises. `REBUILD.md` says what they need, such as nodes with their GPUs, and has one command for each model that fetches its files again into its new volume. That can take hours, and nobody is answered before. A cluster that Tenir runs on again does it without you: the keeper sees that a server waits for its files and fetches them, and `tenir status` says how far that is. Nothing is proven again, and nobody is asked.

## What stops

Everything the keeper does: proofs, repairs, decisions, notifications, drafts and their retirement, and runs on demand with `tenir run`. Changes merged into the record after this are not applied, because Argo CD no longer reads it.

## Putting Tenir back

Where `tenir onboard` set Tenir up, run it again:

```bash
tenir onboard
```

It installs Tenir on the same cluster, through the same context, beside the platform that is there. First it needs the registry's Secret in `tenir-system` again, and it gives the commands that make it. Make any other Secret that you had there yourself, such as [Slack's](slack.md) or [the console's](console.md). If `down` left a build or an upgrade in the middle, Tenir goes on with it: its steps get their whole time again.

By hand, install it with `tenir install`, as the first time, with the same record repository. See [onboarding by hand](onboarding-by-hand.md#7-install-tenir-on-the-cluster).

## Related

- [`tenir install`](../reference/cli.md#tenir-install) in the CLI reference.
- [Security model](../security-model.md), for what the installer's grant allows.
