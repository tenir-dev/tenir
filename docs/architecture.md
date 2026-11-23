# Architecture

This page is the way into Tenir's architecture: what is built, how its parts work together, and why it is built that way. It is for operators who want to know what they are installing, for contributors finding their way around the code, and for anyone reviewing Tenir's design. The words it uses are defined in [concepts](concepts.md); who may do what is in the [security model](security-model.md).

## How these pages are organised

The architecture is described in twelve pages, one for each section of [arc42](https://arc42.org), a common template for architecture documentation. Each page answers one question, and each thing is said once: where another page already says something, such as the security model or a [decision record](adr/README.md), these pages link to it instead of saying it again. They describe what the code on `main` does, and draw nothing that is only planned.

| Section | What it answers |
| --- | --- |
| [1. Introduction and goals](architecture/01-introduction-and-goals.md) | What Tenir does, for whom, which qualities matter most, and what is not built yet. |
| [2. Architecture constraints](architecture/02-architecture-constraints.md) | What Tenir must work within: the projects it builds on, what a cluster and GitHub must offer, and how the project works. |
| [3. Context and scope](architecture/03-context-and-scope.md) | What crosses Tenir's boundary, over which channel, and the platform Tenir installs and keeps. |
| [4. Solution strategy](architecture/04-solution-strategy.md) | The few ideas the rest follows from, and the quality goal each one serves. |
| [5. Building block view](architecture/05-building-block-view.md) | Tenir's parts, how they talk, the keeper's endpoints, and the crates. |
| [6. Runtime view](architecture/06-runtime-view.md) | The keeper's tick; a platform need, a declaration, an acceptance and a run; the gate judging a pull request; a failed step undone; repairs; Tenir moving itself. |
| [7. Deployment view](architecture/07-deployment-view.md) | Where each part runs: a person's machine, GitHub, and the cluster's namespaces. |
| [8. Cross-cutting concepts](architecture/08-cross-cutting-concepts.md) | What holds across the parts: the record as the only state, the life of a step, a workload's states, security, the engine, rendering, adapters and testing. |
| [9. Architecture decisions](architecture/09-architecture-decisions.md) | The decision records, and where each one shows. |
| [10. Quality requirements](architecture/10-quality-requirements.md) | The quality tree, and the scenarios that make each quality concrete, with what shows each one. |
| [11. Risks and technical debts](architecture/11-risks-and-technical-debts.md) | What Tenir does not protect against or has not proven yet, and what the roadmap does about it. |
| [12. Glossary](architecture/12-glossary.md) | The words these pages use that concepts does not define. |

## Where to start

- **An operator** deciding whether to let Tenir into a cluster: sections [1](architecture/01-introduction-and-goals.md), [3](architecture/03-context-and-scope.md) and [7](architecture/07-deployment-view.md), then the [security model](security-model.md) and section [11](architecture/11-risks-and-technical-debts.md).
- **A contributor** about to change the code: sections [5](architecture/05-building-block-view.md), [6](architecture/06-runtime-view.md) and [8](architecture/08-cross-cutting-concepts.md), then [development](contributing/development.md). A change to a part, a flow or a namespace changes its page here in the same pull request.

## The diagrams

The diagrams are written in [Mermaid](https://mermaid.js.org) inside the pages, so that GitHub draws them and they follow your light or dark mode. The text around each one says what it shows, so a page reads without the picture. The same thing has the same name and the same shape in every flowchart:

| Shape | What it stands for |
| --- | --- |
| Rounded ends | A person |
| Box with double sides | Tenir as a whole, or a crate that builds a binary |
| Plain box | One of Tenir's parts, a crate, a namespace Tenir writes in, or a system outside Tenir |
| Hexagon | Part of the platform Tenir installs and keeps: Argo CD, Agent Substrate, AX, gVisor, and their namespaces |
| Cylinder | Stored state: the record repository |
| Solid arrow | A call Tenir's code makes |
| Dashed arrow | A call that someone or something else makes |

In a sequence diagram, a person is a figure and everything else a box; in a state diagram, each box is a state.

## Credit

The structure of these pages, the names of their sections and the questions each one answers come from the [arc42](https://arc42.org) template, version 9.1 of October 2026, created by Dr. Peter Hruschka, Dr. Gernot Starke and contributors, and licensed under [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/). What was changed: the twelve sections are separate pages, with their names in sentence case, and none of the template's help text is kept. What is written into them is Tenir's own, under the project's [licence](../LICENSE).
