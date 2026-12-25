# Packs

A pack is everything Tenir knows about one component it installs and keeps: the release it pins, the images by digest, the parameters and who may change them, the steps of an install, an upgrade and a removal, how each step is checked and undone, and what the component needs from the cluster.

| Pack | Component |
| --- | --- |
| [`agent-substrate`](agent-substrate/) | [Agent Substrate](https://github.com/agent-substrate/substrate) with gVisor, through its own installer run as a Job. |
| [`worker-pool`](worker-pool/) | A pool of gVisor workers for runs, sized from the accepted workloads. |
| [`ax`](ax/) | [AX](https://github.com/google/ax): its server, its database and the network policy that guards it. |
| [`door`](door/) | Tenir's entry point for agents: Agent Substrate's own Envoy, with the routes of the record's accepted agents. |
| [`argo-cd`](argo-cd/) | [Argo CD](https://github.com/argoproj/argo-cd), when the cluster has no GitOps engine, and the projects and applications that read the record. |
| [`cert-manager`](cert-manager/) | [cert-manager](https://github.com/cert-manager/cert-manager), when the cluster has none, for the certificate of KServe's webhook. |
| [`kserve`](kserve/) | [KServe](https://github.com/kserve/kserve)'s controller for language models, with its kinds and the one preset a model without a router needs. |
| [`model-door`](model-door/) | The one address of every model: [Envoy](https://github.com/envoyproxy/envoy), with the routes of the record's models. |
| [`prometheus`](prometheus/) | [Prometheus](https://github.com/prometheus/prometheus), when the cluster has none, for the numbers that models are judged by. |
| [`keda`](keda/) | [KEDA](https://github.com/kedacore/keda), when the cluster has none, for models that may have more than one copy. |
| [`tenir`](tenir/) | Tenir itself: the keeper, its namespace, its rights and the engine. |

`cert-manager`, `kserve`, `model-door`, `prometheus` and `keda` are for models. This release serves none yet and no charter can allow one, so nothing installs them.

Packs ship inside the `tenir` binary, so a release and its pins are one thing. Files copied from upstream live under each pack's `upstream/` and `proto/` folders with upstream's licence, as [THIRD-PARTY-NOTICES.md](../THIRD-PARTY-NOTICES.md) lists.

The pack format is described in [`docs/reference/packs.md`](../docs/reference/packs.md), and [CONTRIBUTING.md](../CONTRIBUTING.md#-changing-a-pack) says how a pack change is proven.
