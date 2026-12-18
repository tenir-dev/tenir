# Record of the lab cluster, before the door

This is the `agents-tried` record before the door's install: Agent Substrate's router already lists the door, the worker pool has its drain hook, and growth's and claims' agents are accepted, but nothing of the door is in `platform/lab/platform.yaml` and no agent is placed yet. It is the base of the gate's cases for the keeper's install of the door. Its generated tree is what `tenir render` writes for it.

To write it again when a pack's pin moves, copy `agents-tried` over this tree, take the door's component and the `agents` list out of `platform/lab/platform.yaml`, delete the generated files under `platform/lab/`, and run `tenir render --repo <this directory> --cluster lab` on it.
