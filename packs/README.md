# Packs

A pack is everything Tenir knows about one component it installs and keeps: the release it pins, the images by digest, the parameters and who may change them, the steps of an install, an upgrade and a removal, how each step is checked and undone, and what the component needs from the cluster.

| Pack | Component |
| --- | --- |
| [`agent-substrate`](agent-substrate/) | [Agent Substrate](https://github.com/agent-substrate/substrate) with gVisor, through its own installer run as a Job. |
| [`worker-pool`](worker-pool/) | A pool of gVisor workers for runs, sized from the accepted workloads. |
| [`ax`](ax/) | [AX](https://github.com/google/ax): its server, its database and the network policy that guards it. |
| [`argo-cd`](argo-cd/) | [Argo CD](https://github.com/argoproj/argo-cd), when the cluster has no GitOps engine, and the projects and applications that read the record. |
| [`tenir`](tenir/) | Tenir itself: the keeper, its namespace, its rights and the engine. |

Packs ship inside the `tenir` binary, so a release and its pins are one thing. Files copied from upstream live under each pack's `upstream/` and `proto/` folders with upstream's licence, as [THIRD-PARTY-NOTICES.md](../THIRD-PARTY-NOTICES.md) lists.

The pack format is described in [`docs/reference/packs.md`](../docs/reference/packs.md), and [CONTRIBUTING.md](../CONTRIBUTING.md#-changing-a-pack) says how a pack change is proven.
