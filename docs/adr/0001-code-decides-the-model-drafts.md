# 0001. Code decides and applies; the model drafts, explains and authors

This record explains why a language model never takes an action in Tenir, and what that costs. It is for contributors who touch the engine or the keeper, and for operators deciding whether to give Tenir a model key.

- **Status:** Accepted
- **Date:** 2026-11-18

## Context

Tenir acts on Kubernetes clusters that teams depend on. To be useful it reads text it does not control: an image's labels and README, the logs of a failed run, the state of a task. A language model is good at turning that text into something a person can read, such as a proposed promise for a workload or the likely cause of a failure.

The same text can steer the model. Anyone who can publish an image, or make an agent print a line, can try to tell the model what to do. If the model's output could act on the cluster, the charter's limits would rest on the model ignoring every instruction hidden in what it reads.

## Decision

Every action Tenir takes is taken by deterministic code, after two checks: the charter allows it, and the promises it affects still hold. The model, which Tenir calls the engine, only writes text for people and proposals for code to check.

The engine has four jobs, each a fixed type in the `tenir-engine` crate:

| Job | What code gives it | What it returns |
| --- | --- | --- |
| Draft | An image's configuration, a trial run's measurements, its labels and README | A proposed promise in the owner's terms, and the questions left open |
| Explain | The failed checks, the task's and the platform's state, the recent changes, and where code found the failure started | The likely cause, in the owner's terms |
| Word a decision | The conflict, the options code computed, and the fallback | The question and the options, in other words, with the same option ids |
| Propose a patch | A pack step that failed its checks, with the files it rendered | A local patch on one of those objects, for ops to review |

Three rules hold for every job:

- **The input is filtered.** Code collects the evidence, passes every string through the secret filter (`tenir-secrets`) and cuts the bundle to 24 KiB before the engine sees it.
- **The output is validated.** `tenir_engine::validate` parses the engine's answer as the job's type and refuses unknown or missing fields, empty or overlong text, and options or files the input did not hold.
- **Nothing it returns is applied directly.** A draft is shown on the owner's pull request, an explanation and a decision's wording go to people, and a patch becomes a pull request for ops.

Tenir works without a model. When the keeper is started without `--engine-model-secret`, it runs no engine, and every place that uses a job has a path without one.

## Consequences

### Good

- A wrong or manipulated answer costs a poor draft or explanation that a person reads. It cannot change the cluster or the record on its own.
- A proposed patch is a pull request titled "A patch for ops to review". The keeper never merges it, and a patch that does not render is dropped before it is opened.
- Tenir can be installed and evaluated with no model key at all.
- The jobs and their outputs are a typed, versioned interface between the keeper and the engine Job, tested without a model.
- The engine runs as its own Job, with a service account that has no token. Its network policy lets it reach the keeper's engine port, DNS, port 443 on public addresses, and the private model addresses ops name in the `tenir` pack's `engineModelCidrs`. It has nowhere to write. The [security model](../security-model.md) lists what it can reach.

### Bad

- Without a model, drafts and explanations are plainer: Tenir fills them from code alone.
- Every new use of the model needs code: a job type, its schema, its validation, and the path without an engine.
- The engine is bounded per job (8 turns, 20 000 tokens in one answer, two minutes, and three corrections of an answer that does not validate), so a long or rambling answer is cut off and the job returns nothing.
- Tenir's tests and end-to-end suite exercise the engine against a stand-in model, which checks the wiring. Tenir does not yet have an evaluation of its jobs against real models.

## Alternatives considered

- **Let the engine act through tools.** The model would call the cluster, the Git host and AX directly, as an agent. There would be fewer parts, but the charter would rest on the model's judgement, and on the model resisting every instruction an image or a log can carry.
