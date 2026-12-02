# 0003. The repository's CI is the gate

This record explains why the check that judges Tenir's changes runs in the record repository's CI rather than in the keeper, and what makes it hold. It is for operators setting up a record repository and for contributors changing `tenir verify`.

- **Status:** Accepted, amended on 2026-11-21, 2026-11-28 and 2026-12-01
- **Date:** 2026-11-18

## Context

The charter says what Tenir may do alone, what needs a person's approval, and what it must never do. Those limits must hold even if the keeper is wrong or taken over. A limit the keeper checks for itself stops holding at the moment it matters most: once the keeper is compromised, it can skip its own check.

Tenir's identity on the Git host can push branches, open and edit pull requests and start workflow runs. So the check must also hold against a pull request that the keeper itself shaped to pass.

## Decision

Every change Tenir makes is a pull request to the record repository. A required check, `tenir verify`, runs in that repository's CI, outside the keeper. It judges the change against the charter read from the base, never from the change itself, and passes only when the charter lets Tenir act alone or the crew it names has approved.

As it stands today, these rules make the check hold against a keeper that is wrong or taken over:

- **Only the gate's own app counts.** The check is posted by the `tenir-verify` GitHub App, whose key the keeper does not hold. The keeper counts no check of that name from any other app, and merges only pull requests whose author is the charter's bot.
- **`tenir accept` waits for the gate.** It approves and merges the declaration's own pull request, and only once the gate's check has passed on its head.
- **A verdict belongs to the default branch.** A pull request into any other branch fails. The workflow judges again when a pull request's base changes and when the default branch moves.
- **Each part of a change is judged by its own class.** Each changed parameter, and each step of a component's change, is judged by the class and undo kind its pack gives it. A step that cannot be undone always goes to ops.
- **What cannot be checked does not pass.** A generated file must equal what its sources render to, rendered with the base's charter. When the judging release cannot render a cluster, every generated file the change touches there fails. A workload's wrapped image that cannot be checked in the registry is not applied: the keeper checks it. A parameter's value cannot write YAML of its own.
- **The judge comes from the platform files, and only moves forward.** The release that judges is the newest of the workflow's and those that `platform/<cluster>/platform.yaml` names at the base and the head (`tenir follows`).
- **A revert is fixed when its change opens.** A change records, as a full commit id, the commit it began from (`tenir starts` reads it). A revert counts only as that commit's tree, byte for byte, and a later change to the commit id is refused.
- **The first build is judged step by step.** On a cluster that has no platform yet, Tenir's whole build is one pull request. Each of its steps is judged by its own class, and the gate refuses a build on any cluster whose base holds more than what `tenir install` applies. The commit a build began from, and its changelog entry, do not change until it ends.
- **One judge.** `tenir verify`, the end-to-end suite and the tests all judge with one function, `tenir_packs::gate::judge`.

## Consequences

### Good

- The keeper cannot widen its own authority. The worst a compromised keeper can do through the record is open pull requests that the gate fails or that wait for people.
- The verdict is a check run on the pull request, with a report that says which change needs whom. Anyone can read it, and ops can run `tenir verify` themselves.
- The gate needs no server of its own: it is a workflow, a binary and the repository's rules.
- A release renders only the versions it pins ([0005](0005-one-release-one-set-of-pins.md)), so the gate can judge a revert of an upgrade without rendering the old version: it compares the tree with the commit the change began from.

### Bad

- **GitHub enforces the gate only where the plan allows a ruleset.** A ruleset that requires a pull request and the `tenir/verify` check from the `tenir-verify` app, with nobody allowed to bypass it, makes GitHub refuse a change that skips the gate. Some plans allow none on a private repository. There the keeper holds the limit, as the 2026-12-01 note says. [Setting up the gate](../guides/gate-setup.md) gives the steps.
- **Authorship is only as good as GitHub's record of who pushed.** Being the author meets a crew's need only when the opener and everyone who pushed to the pull request are in that crew, and a change that Tenir's identity pushed to is judged as Tenir's. The gate reads who pushed from the repository's activity, which holds no fork's pushes and keeps nothing past GitHub's retention, so a pull request from a fork always needs an approval. So that a person can accept Tenir's draft of their own workload, the keeper no longer pushes its draft onto their pull request: it puts it in its card, and `tenir accept` commits it in the person's name.
- **The judging image is named by tag.** The gate's workflow runs Tenir's image, and the judging release's, by tag and not by digest. It has no source of a release's digest that neither a pull request nor Tenir's identity can write.
- **One approval from ops covers the whole first build.** Every step is still judged by its own class, but a single approval meets them all, and Argo CD applies each step's objects once the earlier ones are healthy, before Tenir's own checks of them.
- Every change Tenir makes waits for a CI run.
- The gate's cases run in Tenir's own tests, and the suite runs the same judge on a local Git host. The full set-up on GitHub, with both apps and a ruleset, has not yet been proven end to end with the keeper that ships.

## Alternatives considered

- **Let the keeper check itself.** One place fewer to set up and run, and no limit at all once the keeper is compromised.

## Note, 2026-12-01

The gate now binds on every account. The keeper judges each commit on `main` with the gate's own judgement, and pins Argo CD to the last commit that passed. A failing commit is not applied, and opens a decision to revert it or keep it. A ruleset adds GitHub's enforcement where the plan allows one, and the gate runs on GitHub's own runners, so a person needs no paid plan and no runner. [The security model](../security-model.md#the-gate-without-a-ruleset) says what remains. Onboarding takes the person's own cluster and creates none.
