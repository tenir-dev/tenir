# 0002. Tenir never holds cluster-wide write access

This record explains why the keeper can write only in a few namespaces, and how every other change reaches the cluster. It is for operators deciding what to let Tenir do, and for contributors changing the keeper's rights.

- **Status:** Accepted
- **Date:** 2026-11-18

## Context

Ops already trust a GitOps engine with their cluster, and they review what it applies through Git. A second writer with cluster-wide rights would be a second door into the cluster, and one driven by an agent that reads untrusted text. If that writer were wrong or taken over, nothing outside it would stop it.

## Decision

The keeper writes Kubernetes objects only in its own namespace, `tenir-system`, and creates run Jobs in the teams' runs namespaces, `tenir-runs-<team>`. It reads the rest of the cluster, without Secrets. Every other Kubernetes change reaches the cluster as a commit merged into the record repository, which the GitOps engine applies.

The rights that hold this, all rendered from the `tenir` pack and the renderer:

| Grant | What it allows |
| --- | --- |
| ClusterRole `tenir-reader` | `get`, `list` and `watch` on the core group without `secrets`, and on a fixed list of other groups, none of which holds Secrets. On a platform that can serve a model, also on the kinds a model is served with, each by name. No write. |
| Role `tenir-keeper-pin` in Argo CD's namespace | `patch` on Tenir's applications, by name, to pin them to the commit the keeper accepted. |
| Role `tenir-keeper` in `tenir-system` | Jobs, CronJobs and ConfigMaps; deleting pods; reading pod logs; events and leases. Secrets only by name: the webhook Secrets the charter's `notify` names, and no other. |
| Role `tenir-keeper-runs` in each runs namespace | `create` on Jobs, and nothing else. |
| Role `tenir-keeper-fetch` in the namespace of a team's models, where the charter names a class for their volumes | Creating, following and deleting Jobs, and reading pods and their logs. An admission policy admits only the Job that fetches the files of a model that the record places. |
| Role `tenir-keeper-logs` in the namespace of a team's models | Reading the logs of the pods there, to say why a model's server did not come up. |
| Pod Security on `tenir-system` | The `restricted` level is enforced, so a Job the keeper makes cannot mount the node. |

The GitOps engine applies the record in two Argo CD projects: `tenir-system`, which takes `platform/<cluster>/system/` with cluster-wide kinds, and `tenir-apps`, which takes `platform/<cluster>/apps/` and admits only ConfigMaps and CronJobs, only in `tenir-runs-*` namespaces. A platform with what models run on has a third, `tenir-serving`, which takes `platform/<cluster>/serving/` and admits the kinds that cert-manager, KServe, the door in front of models, Prometheus and KEDA bring, cluster-wide ones included, only in their namespaces. One that can serve a model has a fourth, `tenir-models`, which takes `platform/<cluster>/models/` and admits only the kinds a model is served with, only in the models' namespaces.

## Consequences

### Good

- A keeper that is wrong or taken over can open pull requests, which the gate judges ([0003](0003-the-repository-ci-is-the-gate.md)). It cannot change the cluster outside its namespaces.
- Every change to the platform is a commit that people can read, review and revert with the tools they already use.
- The keeper cannot read the engine's model key or the registry's push credential: only the Jobs that need them mount them.

### Bad

- Every change waits for a pull request, the gate, a merge and a sync. A repair that a cluster-admin could make in a second takes minutes.
- **A Job the keeper creates in `tenir-system` can mount any Secret there,** such as the model key or the push credential. Kubernetes does not check the keeper's own rights for what a pod it creates mounts. Closing this needs a rule on what such a Job may contain, which Tenir does not have yet.
- **A run's Job is the keeper's to write.** Kubernetes checks only that the keeper may create a Job in the runs namespace, not what the Job holds, so a keeper that is taken over could make one that mounts a team's credential there.
- **The trial account may patch every Job in `tenir-system`.** A trial's run driver writes its result onto its own Job, and Kubernetes cannot narrow `patch` to one Job whose name is generated.
- **Agent Substrate's installer runs as cluster-admin.** It creates CRDs, cluster roles and their bindings, namespaces and trust bundles. Only that pack's Jobs run under the account, in `tenir-install`, which only the GitOps engine writes to, from the record. The binding stays after the Jobs end, because upgrades run under it again.
- **AX's objects are not Kubernetes objects.** Gateways and workspaces live in AX, and the keeper syncs them to AX's API from the merged `ax/` tree of the record. AX checks no caller, so this rests on AX's network policy and on the keeper.

The [security model](../security-model.md) lists each of these with the rest of what Tenir does not hold.

## Alternatives considered

- **Write through the Kubernetes API with a cluster-admin role.** Faster, and simpler to build, but with no gate between Tenir and the cluster: the charter's limits would hold only as long as the keeper did.
