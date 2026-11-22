# 0006. Outside systems are touched through adapters

This record explains why each system Tenir talks to sits behind one adapter, and what that buys and costs. It is for contributors who add support for another system or follow an upstream change.

- **Status:** Accepted
- **Date:** 2026-11-18

## Context

AX, Agent Substrate, the GitOps engine and the Git host are separate projects that move on their own schedules. AX has no releases yet, so Tenir pins it by commit. Agent Substrate publishes no installer image, and some of its behaviour is not written in its documentation, so Tenir [measured it](../reference/upstream.md) before depending on it. If the keeper called each of them wherever it needed to, every upstream change would spread through the keeper's code.

## Decision

Each outside system has one adapter, and the keeper reaches it only through that adapter:

| System | Adapter | What it holds |
| --- | --- | --- |
| AX | `tenir-ax` | AX's gRPC API: gateways, workspaces and tasks, generated from the protos the AX pack carries |
| Agent Substrate | `tenir-substrate` | The installer's settings, worker pools, actors' logs and usage, and the guest services a task serves, from the protos the Agent Substrate pack carries |
| The GitOps engine | `tenir-cluster` | Whether the engine applied a revision of the record, and whether it is healthy. Argo CD is the only engine today. |
| The Git host | `tenir-githost` | Pull requests, the gate's check and approvals, and repository work through `git`, for GitHub and for a local Git host |

What the keeper does with them is behind traits too: the trials, scenarios and runs that an upgrade step uses, the release source Tenir upgrades itself from, and the platform checks.

The knowledge of how to install, check, upgrade and remove each component lives in its pack, not in the adapter. A change upstream costs one adapter and one pack.

## Consequences

### Good

- The local Git host made the end-to-end suite and the CLI's tests possible without GitHub: the suite drives the keeper through pull requests on a Git server it runs itself.
- AX's upgrade steps live in its pack, and the keeper's part in them is behind traits, so the upgrade is tested with fakes before it runs on a cluster.
- AX's and Agent Substrate's adapters have live tests against the real systems on the suite's cluster, apart from the keeper's logic, and the GitHub adapter is tested against a mock of GitHub's API.

### Bad

- Argo CD is the only GitOps engine, and GitHub the only hosted Git host. Adding Flux, for example, means an adapter, the ordering marks the renderer writes for it, and a way to install it.
- An adapter is one more layer to keep in step with upstream, and an upstream change that alters behaviour rather than an API still reaches the keeper's logic.

## Alternatives considered

- **Call each system where it is needed.** Less code at first, and every upstream change spread through the keeper.
