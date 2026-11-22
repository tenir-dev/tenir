# Changelog

All notable changes to Tenir are recorded here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and Tenir uses [Semantic Versioning](https://semver.org/). Until 1.0, a minor release may change the record's format; its entry says how to move.

## [Unreleased]

The first release from this repository. Tenir was developed privately before; its earlier releases are not part of this repository's history, and version numbers carry on from them.

### What Tenir does in this release

- Builds gVisor, Agent Substrate, a worker pool and AX on a Kubernetes cluster from an approved charter, through pull requests to a record repository, with every step's checks and evidence in the changelog.
- Turns an agent's container image into a kept task: `tenir declare`, a trial and a drafted workload with its card, `tenir accept`, placement, scheduled and on-demand runs, and run checks.
- Judges every change with the gate, `tenir verify`, against the charter of the base revision: who may change what, with whose approval.
- Keeps the platform: checks, repairs, upgrades with undo, decisions for ops when a change needs a person, and `tenir hold`, `pin` and `release`.
- Takes itself and the platform off a cluster, and rebuilds the platform from the record alone.

See the [security model](docs/security-model.md) for what this release does not protect against.
