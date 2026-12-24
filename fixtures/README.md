# Fixtures

The data the tests read: records, gate cases, rendered trees and sample agents. Nothing here is real: every person, team, repository and image is invented.

| Folder | What it holds |
| --- | --- |
| [`records/`](records/) | Record files and whole record trees, valid and invalid, that the record, gate and keeper tests read. `build/` and `first-task/` are the records the end-to-end suite starts from. |
| [`gate/`](gate/) | One pull request per folder for `tenir verify`, with the verdict it must reach. See its README. |
| [`changes/`](changes/) | Pairs of revisions, and the changes Tenir must see between them. See its README. |
| [`packs/`](packs/) | Records whose rendered output the pack tests compare. |
| [`render/`](render/) | Records in each phase of a component's life, for the renderer. |
| [`agents/`](agents/) | The sample agents the suite turns into kept tasks: `echo`, and `chat`, which calls the model stand-in; and `notes`, an agent that serves HTTP and keeps notes in a directory, for the tests of agents that run as services. |
| [`model-standin/`](model-standin/) | A stand-in for an OpenAI-compatible model API, for the suite and the engine's tests. |
| [`model-proof/`](model-proof/) | Reports of inference-perf on a stand-in for a model, for the tests of what a model's proof says. See its README. |
| [`secrets/`](secrets/) | Text for the secret filter's tests. Every secret in it is fake. |
| [`console/`](console/) | The record that the console's page tests show through a stand-in keeper: workloads in each state, decisions open, answered and withdrawn, a build and a proof in the changelog. |

## The identities

Fixtures use the same invented people throughout, so that a test reads like a story:

| Login | Who |
| --- | --- |
| `avery` | Ops. Owns the charter and the platform. |
| `alice`, `bob` | Team `growth`, which owns most of the sample workloads. |
| `carol` | Team `claims`. |
| `mallory` | Someone who tries what the charter does not allow. |
| `tenir[bot]` | Tenir's own GitHub identity. |

The cluster is `lab`, record repositories are `acme/record`, and sample images are under `ghcr.io/acme/`.
