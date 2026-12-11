# Uninstalling Tenir

This guide takes Tenir off a cluster, and says what stays and what stops. It is for ops: the people who installed Tenir and may delete namespaces and cluster roles.

Tenir keeps a cluster's agent platform; it does not run the work. Removing it stops the keeping and leaves the work running. Scheduled runs go on, and the record repository holds enough to rebuild the platform without Tenir.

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

Run the commands in order, with `kubectl` pointed at the cluster and an identity that may delete namespaces, cluster roles and cluster role bindings. The commands name no context: check which cluster `kubectl` points at first, with `kubectl config current-context`, or add `--context <your-context>` to each. For the cluster `lab` with Tenir 0.8.2's packs they are:

```bash
# 1. Argo CD stops applying the record.
kubectl -n argocd delete application tenir-system tenir-apps --ignore-not-found
kubectl -n argocd delete appproject tenir-system tenir-apps --ignore-not-found
kubectl -n argocd delete rolebinding,role tenir-keeper-pin --ignore-not-found

# 2. The keeper, its settings, its Secrets and its accounts.
kubectl delete namespace tenir-system --ignore-not-found
kubectl delete clusterrolebinding,clusterrole tenir-reader --ignore-not-found
```

What each step deletes:

1. **Argo CD's applications for the record**, `tenir-system` and `tenir-apps`, and their projects. Argo CD then stops applying the record. The applications carry no finalizer, so deleting them leaves the objects they applied as they are. This step comes first: while Argo CD applies the record, it would put the keeper back. Its third command deletes the Role and the RoleBinding `tenir-keeper-pin`, which let the keeper patch those two applications.
2. **The keeper**: its namespace, `tenir-system`, with its Deployment, settings, Secrets and accounts. Then its cluster-wide reader, `tenir-reader`. The registry's Secrets that you made in `tenir-system` go with the namespace, whether you run these commands or `tenir onboard down`: make them again before you put Tenir back.

## What stays

- **The scheduled runs.** Each workload's CronJob stays in its team's runs namespace, `tenir-runs-<team>`, with the run driver's account and its access to AX. The run driver ships in Tenir's image, but it needs AX and Agent Substrate, not the keeper. To start a run by hand:

  ```bash
  kubectl -n tenir-runs-<team> create job <name>-now --from=cronjob/<name>
  ```

- **The platform**: Agent Substrate, AX, the worker pool and the credential provider's policy, as the record last rendered them.
- **One cluster-wide grant.** The ClusterRoleBinding `tenir-agent-substrate-installer` binds `cluster-admin` to the service account `agent-substrate-installer` in the namespace `tenir-install`. Agent Substrate's install and upgrade Jobs run under it, and it does not go when they end. Delete it, and the `tenir-install` namespace, once nothing will install or upgrade Agent Substrate again:

  ```bash
  kubectl delete clusterrolebinding tenir-agent-substrate-installer
  kubectl delete namespace tenir-install
  ```

- **Argo CD.** When Tenir installed it, because the cluster had none, it stays in `argocd` and no longer applies the record. Remove it as [Argo CD's own documentation](https://argo-cd.readthedocs.io/en/stable/operator-manual/installation/) says, if nothing else uses it. When Argo CD was there before Tenir, it stays as it was.
- **Grants the platform gave the keeper's account**: the Role and RoleBinding `tenir-keeper-egress-log` in Agent Substrate's namespace, and the trial access `tenir-trial` in the worker pool's namespace. They name an account that no longer exists.
- **The record repository.** `platform/<cluster>/REBUILD.md` lists the commands that rebuild the platform on an empty cluster with `kubectl` alone, without Tenir.

## What stops

Everything the keeper does: proofs, repairs, decisions, notifications, drafts and their retirement, and runs on demand with `tenir run`. Changes merged into the record after this are not applied, because Argo CD no longer reads it.

## Putting Tenir back

Install it again with `tenir install`, as the first time, with the same record repository. See [onboarding by hand](onboarding-by-hand.md#7-install-tenir-on-the-cluster).

## Related

- [`tenir install`](../reference/cli.md#tenir-install) in the CLI reference.
- [Security model](../security-model.md), for what the installer's grant allows.
