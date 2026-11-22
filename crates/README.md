# Crates

Tenir is one Rust workspace. Each crate has one job, and the boundaries are deliberate: the charter is decided in one place, the generated tree is produced in one place, and every outside system is reached through an adapter of its own.

| Crate | What it holds |
| --- | --- |
| [`tenir`](tenir/) | The `tenir` command line: every command a person runs, and `tenir keeper`, which runs inside the cluster. |
| [`tenir-keeper`](tenir-keeper/) | The keeper: on every tick it reads the record, checks the platform and the runs, and moves the cluster one step toward what the record asks, through pull requests. |
| [`tenir-charter`](tenir-charter/) | The only place that decides what the charter allows. The keeper and the gate both ask it. |
| [`tenir-record`](tenir-record/) | The shape of every file in a record repository, and the JSON schemas generated from it. |
| [`tenir-packs`](tenir-packs/) | The packs Tenir ships, and the only place that renders the generated tree. |
| [`tenir-api`](tenir-api/) | What a person may do (declare, accept, run, decide, hold, pin, release, retire), done in their name through the Git host. |
| [`tenir-githost`](tenir-githost/) | The Git host: pull requests, the gate's result, approvals and merges. GitHub, and a local host for tests. |
| [`tenir-cluster`](tenir-cluster/) | Access to the cluster: read-only outside Tenir's own namespaces, the collectors behind preflight, and the GitOps adapter. |
| [`tenir-substrate`](tenir-substrate/) | Agent Substrate: the installer's settings, worker pools, an actor's log and exit record, and its usage. |
| [`tenir-ax`](tenir-ax/) | AX: gateways, workspaces and tasks, over AX's gRPC API. |
| [`tenir-oci`](tenir-oci/) | Registries and images: the registry probe, image inspection, and the wrap that appends AX's runner to an image. |
| [`tenir-engine`](tenir-engine/) | The engine that drafts: typed evidence in, a validated document out. Nothing it returns is applied directly. |
| [`tenir-secrets`](tenir-secrets/) | The secret filter that everything shown to the engine passes through first. |

The end-to-end suite is a crate too, under [`suite/`](../suite/). See [`docs/architecture.md`](../docs/architecture.md) for how the parts fit together.
