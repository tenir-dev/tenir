# Roadmap

Where Tenir is going, in order. Plans change when users ask for something else.

## Now: ready for a real cluster

- **The judging image pinned by digest** in the gate's workflow.
- **Work goes on while a change waits.** Today one change that waits for its approval stops the keeper's other work.
- **Tenir moving itself** between releases, end to end.

## Next

- **A first production-like cluster:** more than one node, with a private registry and a real snapshot store. Tenir has run on two nodes of GKE, with a private registry. Snapshots have been written only on a cluster of one node, to a small S3-compatible store inside it; a provider's bucket is not proven yet, and Cloud Storage's S3 interface refuses the plugin's uploads ([#184](https://github.com/tenir-dev/tenir/issues/184), [agent-substrate/substrate#4086](https://github.com/agent-substrate/substrate/issues/4086)).
- **What of agents as long-running services is not built:** taking a placed agent off the platform when it is retired, a canary agent, checks from live traffic, callers outside the cluster, ports other than 80 and WebSockets, memory that survives a suspend, and backups of kept files, among others, as [your first agent](docs/guides/first-agent.md#what-is-not-built) lists.

## Later

- More GitOps engines (Flux), each as one adapter and one pack, and managed clusters other than GKE (EKS), when users need them. GKE has needed no adapter or pack of its own: Tenir runs there with the packs it runs on any cluster.
- Evaluation of the engine's drafts against real models.
- **The console, further:** a view for one team, sign-ins that outlive a restart, and more than one cluster in one console.

Something missing? Open a feature request.
