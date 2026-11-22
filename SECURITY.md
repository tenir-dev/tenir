# Security policy

Tenir runs with real rights on real clusters and acts on behalf of a team, so security reports are taken seriously and handled privately.

## Reporting a vulnerability

**Please do not open a public issue, discussion or pull request for a security problem.**

Report it privately, in either of these ways:

1. **GitHub's private vulnerability reporting:** on this repository's **Security** tab, choose **Report a vulnerability**. This is the preferred way.
2. **E-mail:** [security@tenir.dev](mailto:security@tenir.dev).

Include what you can of:

- the affected version (`tenir --version`) or commit;
- the component: the CLI, the keeper, the gate (`tenir verify`), a pack, or a release artifact;
- how to reproduce it, and what an attacker gains;
- whether it is already public anywhere.

## What happens next

| When | What |
| --- | --- |
| Within 5 working days | You get an acknowledgement. |
| Within 15 working days | You get a first assessment: whether it is a vulnerability, how severe, and a plan. |
| Until it is fixed | You get updates at least every two weeks. |
| When the fix is released | A GitHub security advisory credits you, unless you ask not to be named. |

Tenir follows coordinated disclosure. Please give the project 90 days from your report, or until a fix is released if that is sooner, before you disclose it publicly. If a fix needs longer, the advisory says why.

## Supported versions

Tenir is young and moves fast. Security fixes go into the latest minor release only.

| Version | Supported |
| --- | --- |
| Latest minor release | Yes |
| Anything older | No: please upgrade |

## Scope

In scope: Tenir's own code in this repository, the packs it ships, the gate's workflow that `tenir init` writes, and Tenir's release artifacts (binaries and images).

Out of scope, and best reported upstream:

- vulnerabilities in [Agent Substrate](https://github.com/agent-substrate/substrate), [AX](https://github.com/google/ax), [Argo CD](https://github.com/argoproj/argo-cd), [gVisor](https://github.com/google/gvisor) or Kubernetes themselves;
- the limits that the [security model](docs/security-model.md) already lists under what Tenir does not protect against. A way to get past one of them that the model does not describe is in scope.

If you are unsure, report it: a report that turns out to be out of scope is still welcome.
