# 4. Solution strategy

This page gives the few ideas that the rest of Tenir's architecture follows from, and which quality goal each one serves. It is for anyone who wants the reasons before the details; each row links to the decision record that argues it and the section that shows it.

## How each quality goal is met

| Quality goal | Approach | Details |
| --- | --- | --- |
| Bounded authority | The keeper writes Kubernetes objects only in `tenir-system`, and creates run Jobs in the teams' runs namespaces. Every other change is a pull request to the record that the gate judges in the record's own CI, against the charter of the base revision, under an identity the keeper does not hold. Argo CD, which ops already trust, applies what merges. | [Decision records 0002](../adr/0002-no-cluster-wide-write.md) and [0003](../adr/0003-the-repository-ci-is-the-gate.md); [3. Context and scope](03-context-and-scope.md); [how the gate judges](06-runtime-view.md#how-the-gate-judges-a-pull-request) |
| The model only drafts | The engine runs as its own short-lived Job with no Kubernetes rights. Its input is collected and filtered by code, its output is a typed document that code validates, and nothing it returns is applied directly. Every use of it has a path without it. | [Decision record 0001](../adr/0001-code-decides-the-model-drafts.md); [the engine](08-cross-cutting-concepts.md#the-engine) |
| The work outlives Tenir | A workload's schedule is a CronJob that Tenir renders into the record and Argo CD applies. Its runs are Jobs whose driver ships in Tenir's image and needs AX and Agent Substrate, not the keeper. | [Decision record 0004](../adr/0004-a-run-does-not-need-tenir.md); [a run](06-runtime-view.md#a-run) |
| Rebuildable and reviewable from Git | The record and the cluster are the only state. The keeper reads them again on every tick, writes each step's evidence into the changelog, and renders `REBUILD.md`, the commands that rebuild the platform without it. | [Decision record 0007](../adr/0007-truth-in-git-no-database.md); [the record is the only state](08-cross-cutting-concepts.md#the-record-is-the-only-state) |
| Only tested combinations run | Packs ship inside the release, and each pins one version of its component, with its images by digest. The gate renders a generated file again to judge it. An upgrade's undo goes back to the commit the change began from, since a release cannot render an older version. | [Decision record 0005](../adr/0005-one-release-one-set-of-pins.md); [rendering](08-cross-cutting-concepts.md#rendering) |

## The decomposition

- **One keeper, one step at a time.** The keeper is one process that ticks, reads everything again, and takes at most one step on the platform per tick. One change moves at a time, which keeps every step reviewable and every undo simple, at the cost of one waiting change holding back the rest.
- **Packs are data, the keeper is code.** What to install, check, upgrade and remove, and at which version, lives in a pack. The planner, the renderer, the step executor and the gate are code, and a pack runs none of its own.
- **Adapters at the edges.** AX, Agent Substrate, the GitOps engine and the Git host are each reached through one crate ([decision record 0006](../adr/0006-outside-systems-through-adapters.md)), so an upstream change costs one adapter and one pack.
- **One binary.** The command line, the gate, the keeper, the run driver and every Job Tenir starts are one Rust binary, in one image, so what judges a change and what makes it are the same code at the same release.

## The main technologies

| For | Tenir uses |
| --- | --- |
| The language | Rust, in one workspace, with Tokio for asynchronous work |
| Kubernetes | `kube` and `k8s-openapi` |
| GitHub | `octocrab` for its API, and the `git` binary for the repository itself |
| AX and Agent Substrate | `tonic` and `prost`, generated from the protos their packs carry |
| Registries and images | `oci-client` and `oci-spec` |
| The packs' templates | MiniJinja |
| The engine | `adk-rust`, against an endpoint that speaks OpenAI's API, or Anthropic's Messages API |
| The keeper's endpoints | `axum` |
