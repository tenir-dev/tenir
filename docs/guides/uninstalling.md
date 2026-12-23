# Uninstalling Tenir

This guide takes Tenir off a cluster, and says what stays and what stops. It is for ops: the people who installed Tenir and may delete namespaces and cluster roles.

Tenir keeps a cluster's agent platform; it does not run the work. Removing it stops the keeping and leaves the work running. Scheduled runs go on, the agents that Tenir placed and let in keep answering their callers, and the record repository holds enough to rebuild the platform without Tenir. An agent still tried before it serves when the keeper goes, its entry in `platform.yaml` marked `trying: true`, serves nobody for good: its file lists only the team's trial account as its caller, and only the keeper lets the callers in.

## With one command

On a cluster that `tenir onboard` set up, `tenir onboard down` deletes what the commands on this page delete, except the Role and the RoleBinding `tenir-keeper-pin` in `argocd` ([#298](https://github.com/tenir-dev/tenir/issues/298)): the third command of step 1 below removes those. It goes through the context that onboarding was given, and asks first unless you pass `--yes`.

```bash
tenir onboard down
```

To see each command first, or on a cluster that was set up by hand, print the commands and run them yourself.

## Print the commands

`tenir install --uninstall` prints the commands for one cluster, in order, with the namespaces of the packs in the release you run. It prints only; nothing is deleted until you run them.

```bash
tenir install --cluster lab --uninstall
```

If Argo CD was on the cluster before Tenir, add `--gitops argo-cd`. The commands are the same; the notes on what stays then say that Argo CD stays as it was before Tenir.

```bash
tenir install --cluster lab --uninstall --gitops argo-cd
```

## Run them

Run the commands in order, with `kubectl` pointed at the cluster and an identity that may delete namespaces, cluster roles and cluster role bindings. The commands name no context: check which cluster `kubectl` points at first, with `kubectl config current-context`, or add `--context <your-context>` to each. For the cluster `lab` with Tenir 0.9.0's packs they are:

```bash
# 1. Argo CD stops applying the record.
kubectl -n argocd delete application tenir-system tenir-apps tenir-models --ignore-not-found
kubectl -n argocd delete appproject tenir-system tenir-apps tenir-models --ignore-not-found
kubectl -n argocd delete rolebinding,role tenir-keeper-pin --ignore-not-found

# 2. The keeper, its settings, its Secrets and its accounts.
kubectl delete namespace tenir-system --ignore-not-found
kubectl delete clusterrolebinding,clusterrole tenir-reader --ignore-not-found
```

What each step deletes:

1. **Argo CD's applications for the record**, `tenir-system` and `tenir-apps`, and `tenir-models` on a platform that has KServe, and their projects. Argo CD then stops applying the record. The applications carry no finalizer, so deleting them leaves the objects they applied as they are. This step comes first: while Argo CD applies the record, it would put the keeper back. Its third command deletes the Role and the RoleBinding `tenir-keeper-pin`, which let the keeper patch those applications.
2. **The keeper**: its namespace, `tenir-system`, with its Deployment, settings, Secrets and accounts. Then its cluster-wide reader, `tenir-reader`. The registry's Secrets that you made in `tenir-system` go with that namespace, whether you run these commands or `tenir onboard down`: make them again before you put Tenir back. The copies of the pull Secret that you made in `tenir-door` and in each team's runs namespace for agents are in other namespaces and stay.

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
- **The parts of the models, once a release serves them.** They keep serving, as the agents do. Beside each team's namespace `tenir-models-<team>`, one part is cluster-wide where the charter names `checkpoints.storageClass`: the guard on the keeper's right to fetch a model's files, the ValidatingAdmissionPolicy and its binding `tenir-keeper-fetch-<team>`. It holds nobody but the keeper, and goes with `kubectl delete validatingadmissionpolicybinding,validatingadmissionpolicy tenir-keeper-fetch-<team>`.
- **One cluster-wide grant.** The ClusterRoleBinding `tenir-agent-substrate-installer` binds `cluster-admin` to the service account `agent-substrate-installer` in the namespace `tenir-install`. Agent Substrate's install and upgrade Jobs run under it, and it does not go when they end. Delete it, and the `tenir-install` namespace, once nothing will install or upgrade Agent Substrate again:

  ```bash
  kubectl delete clusterrolebinding tenir-agent-substrate-installer
  kubectl delete namespace tenir-install
  ```

- **Argo CD.** When Tenir installed it, because the cluster had none, it stays in `argocd` and no longer applies the record. Remove it as [Argo CD's own documentation](https://argo-cd.readthedocs.io/en/stable/operator-manual/installation/) says, if nothing else uses it. When Argo CD was there before Tenir, it stays as it was.
- **Grants the platform gave the keeper's account**: the Role and RoleBinding `tenir-keeper-egress-log` in Agent Substrate's namespace, and the trial access `tenir-trial` in the worker pool's namespace. They name an account that no longer exists.
- **The record repository.** `platform/<cluster>/REBUILD.md` lists the commands that rebuild the platform on an empty cluster with `kubectl` alone, without Tenir.

## Taking the agents off

Do this after step 1 above: while Argo CD applies the record, it puts these objects back. And do it only when no caller needs the agents: the door stops answering them. Take the door first, then each team's driver.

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

## What stops

Everything the keeper does: proofs, repairs, decisions, notifications, drafts and their retirement, and runs on demand with `tenir run`. Changes merged into the record after this are not applied, because Argo CD no longer reads it.

## Putting Tenir back

Install it again with `tenir install`, as the first time, with the same record repository. See [onboarding by hand](onboarding-by-hand.md#7-install-tenir-on-the-cluster).

## Related

- [`tenir install`](../reference/cli.md#tenir-install) in the CLI reference.
- [Security model](../security-model.md), for what the installer's grant allows.
