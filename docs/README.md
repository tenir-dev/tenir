# Tenir documentation

Tenir is an open source agent that builds, runs and keeps an AI platform on your own Kubernetes cluster, through pull requests that your rules judge and your people approve. These pages are written for someone who has never used it.

## Start here

- [Quickstart](quickstart.md): from your own cluster and registry to a kept task, with `tenir onboard`.
- [Concepts](concepts.md): the record, the charter, workloads, packs, the keeper and the gate, in plain words.
- [Architecture](architecture.md): the parts, and how a change flows through them.
- [Security model](security-model.md): who may do what, what the gate enforces, and what Tenir does not protect against.

## Guides

- [Onboarding by hand](guides/onboarding-by-hand.md): each step of the quickstart, done yourself
- [Your first workload](guides/first-workload.md): a team's own image, declared, accepted and kept, then a new version
- [Your first agent](guides/first-agent.md): an image that serves HTTP, declared, accepted, tried and called through the door
- [Tenir on Google Kubernetes Engine](guides/gke.md): from a Google Cloud project to a kept task, then an upgrade
- [Setting up the gate on GitHub](guides/gate-setup.md)
- [Tenir in Slack](guides/slack.md)
- [Tenir's console](guides/console.md)
- [Upgrading Tenir and the platform](guides/upgrading.md)
- [Uninstalling](guides/uninstalling.md)

## Reference

- [The `tenir` command line](reference/cli.md)
- [The record repository](reference/record.md): every file, generated from the schemas.
- [Packs](reference/packs.md): the format of a pack.
- [How the upstream projects behave](reference/upstream.md): what Tenir measured of Agent Substrate and AX.

## Design decisions

- [Decision records](adr/README.md): the commitments that shape Tenir, and why.

## Contributing

- [Development](contributing/development.md): building and finding your way around the code.
- [Testing](contributing/testing.md): unit tests, snapshots, the gate's cases and the end-to-end suite.
- [Releasing](contributing/releasing.md): how a release is made and what it carries.

See also [CONTRIBUTING.md](../CONTRIBUTING.md), [SECURITY.md](../SECURITY.md) and [SUPPORT.md](../SUPPORT.md).
