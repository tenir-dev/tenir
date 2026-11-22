# Roadmap

Where Tenir is going, in order. Plans change when users ask for something else; the issues labelled `roadmap` hold the details and the discussion.

## Now: ready for a real cluster

- **The gate proven on GitHub.** The gate's rules are tested case by case; the next step is running every case through GitHub's own ruleset and protected environment, including the ways around it.
- **Authority belongs to whoever pushed.** Today the gate counts a pull request's opener; it should count everyone who pushed to it.
- **The judging image pinned by digest** in the gate's workflow.
- **Work goes on while a change waits.** Today one change that waits for its approval stops the keeper's other work.
- **Tenir moving itself** between releases, end to end.

## Next

- **A first production-like cluster** beyond kind, with private registries and a real snapshot store.
- **A console** that shows the platform, its workloads and the decisions that wait, on top of the read endpoints the keeper already serves.
- **Agents as long-running services** on Agent Substrate, not only as tasks.

## Later

- More GitOps engines (Flux) and managed clusters (GKE, EKS), each as one adapter and one pack, when users need them.
- Evaluation of the engine's drafts against real models.

Something missing? Open a feature request.
