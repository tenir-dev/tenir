# Roadmap

Where Tenir is going, in order. Plans change when users ask for something else.

## Now: ready for a real cluster

- **The judging image pinned by digest** in the gate's workflow.
- **Work goes on while a change waits.** Today one change that waits for its approval stops the keeper's other work.
- **Tenir moving itself** between releases, end to end.

## Next

- **A first production-like cluster:** more than one node, with a private registry and a real snapshot store. Tenir has run on one node of GKE, with a private registry and a small S3-compatible store in the cluster.
- **Agents as long-running services** on Agent Substrate, not only as tasks.

## Later

- More GitOps engines (Flux) and managed clusters (GKE, EKS), each as one adapter and one pack, when users need them.
- Evaluation of the engine's drafts against real models.
- **The console, further:** a view for one team, sign-ins that outlive a restart, and more than one cluster in one console.

Something missing? Open a feature request.
