# Quickstart

This page takes you from a machine with Docker to an agent that Tenir runs and keeps, on a kind cluster of your own. One line installs `tenir`, and `tenir onboard` does the rest, with you or with your coding agent: you run two commands, answer its questions, and click four pages on GitHub. It is for someone trying Tenir for the first time; the [concepts](concepts.md) page has the words in one place.

`tenir onboard` comes with Tenir's next release, and until then the steps by hand are in [onboarding by hand](guides/onboarding-by-hand.md), which also says what `tenir onboard` does at each step.

## What you need

| What | Why |
| --- | --- |
| A Mac on arm64, or Linux on amd64 or arm64 | Tenir's releases are built for these three |
| Docker, with about 8 GiB of memory and 6 CPUs given to it | Runs the kind cluster, its registry and the gate's runner. The platform's requests alone come to more than 4 CPUs, and the images that onboarding copies into the cluster's registry take 4.6 GB of Docker's disk. |
| A Linux kernel 6.7 or newer, or 6.6.23 or newer in the 6.6 series, in Docker's VM or host | Agent Substrate's image cache needs overlayfs's `lowerdir+` option |
| [`gh`](https://cli.github.com/), signed in, with the scopes `repo`, `read:org` and `workflow` | Creates the record repository and its gate, as you. `gh auth login` gives the first two, and `gh auth refresh -h github.com -s workflow` adds the third. |
| A GitHub account on Pro, or an organisation on Team | Rulesets and environments on a private repository |

`tenir onboard discover`, in step 2, checks each of these and says what to change. It does not need the kernel's memory pressure counters (PSI), but without them Tenir does not learn that a run was killed for memory. Rancher Desktop's VM has them off; [onboarding by hand](guides/onboarding-by-hand.md#what-you-need) says how to see them.

Nothing else: `tenir onboard` uses your `kind` from v0.33.0 on, or fetches that release itself and checks its sum, and needs no Go, Rust, `kubectl`, `crane` or `jq`.

## 1. Install Tenir

```bash
curl -fsSL https://dl.tenir.dev/install.sh | bash
```

It downloads the newest release's archive for this machine, checks it against the release's `SHA256SUMS`, and installs `tenir` into `/usr/local/bin` when you may write there, or into `~/.local/bin`. It needs no GitHub sign-in, and asks nothing. It ends by naming the next command, and says so when the folder it chose is not on your `PATH`.

## 2. See what onboarding will do

```bash
tenir onboard discover
```

It reads the machine, GitHub, the cluster and the registry, and changes nothing. It prints what it found, then the plan to "kept": each step, and whether `tenir` does it, it is a page for you to click, or it is a choice made for you that a flag changes, such as `--owner` for the record's owner and `--cluster` for the cluster's name. A finding that is missing says how to fix it.

## 3. Onboard

```bash
tenir onboard
```

It runs the plan's steps in order. Before its first change on each side it asks once: before it creates the kind cluster and its registry in Docker, and before it creates the record repository on GitHub. Later it asks twice more, in your name as ops: to approve the platform's first build, and to approve the sample task's placement, the two pull requests that the charter asks ops about. `--yes` answers the first two questions beforehand, and `--approve build,placement` the last two.

If a step stops, it says why. Run `tenir onboard` again once that is fixed: it goes on from the step after the last one done.

### Or let your coding agent do it

Give your coding agent, such as Claude Code, this, and answer what it asks:

```text
Install Tenir with `curl -fsSL https://dl.tenir.dev/install.sh | bash`, then run `tenir onboard guide` and follow it.
```

`tenir onboard guide` prints what the agent follows, and it is part of `tenir`, so it matches the release. The agent runs `tenir onboard discover` and shows you the plan, asks you each choice and question once before any change, then takes the steps with `tenir onboard next`, telling you when a page on GitHub is yours to click. It passes `--yes` and `--approve` only on your word, and never reads a key's file. When an agent runs it, `tenir onboard` asks nothing at a prompt: it stops with exit status 2, and says what it waits for.

## What you will click

`tenir onboard` starts a page on this machine, prints its address, and opens it in your browser when it can. From there, GitHub's pages take you through four clicks, one on each page:

1. Create the app `tenir-verify-<owner>`, the gate's identity.
2. Install it on the record repository alone.
3. Create Tenir's own app, `tenir-<owner>`.
4. Install and authorise it on the record repository alone. The same click signs you in to Tenir.

You copy nothing. Each app's ID, key and secrets come back from GitHub to `tenir onboard`, which keeps them in files that you alone can read and puts each where it belongs: the gate's key in the record's protected environment, and Tenir's key on the cluster.

## What you have at the end

- A private record repository on GitHub, `<owner>/tenir-record` unless you named another with `--repository`. It holds the charter, the platform and every step's evidence, behind the gate: the two apps, the environment `tenir-verify` and the ruleset `tenir-gate`.
- A kind cluster, `tenir` unless you named another with `--cluster`, with its own registry. On it are Argo CD and the keeper, which `tenir onboard` installed, and Agent Substrate, Tenir as a component of the platform, the worker pool and AX, which the keeper built in a pull request that the gate judged and you approved.
- The sample task `echo`, declared for the team `growth`, placed and kept: its scenario proven, with the evidence in the record's changelog.
- `tenir` working from any new shell, with nothing to export: onboarding keeps the record's name, the apps' IDs and the keeper's address beside your sign-in.
- The gate's runner, a container on this machine. The [security model](security-model.md#the-gates-runner-on-kind) says what it holds.

```bash
tenir status growth/echo
tenir run growth/echo
tenir runs growth/echo
```

`tenir status growth/echo` shows the workload's card: what Tenir keeps true and what the workload may use. `tenir run` starts a run now, and `tenir runs` lists the recent ones with their exit codes.

`tenir onboard down` takes down what onboarding made on this machine: the kind cluster, its registry and network, and the gate's runner. The record repository and the two apps stay on GitHub until you delete them.

## Next

- [Onboarding by hand](guides/onboarding-by-hand.md): each step that `tenir onboard` takes, done yourself, and [what it does not show](guides/onboarding-by-hand.md#what-this-page-does-not-show): a real cluster, a model, notifications, reach and credentials.
- [Concepts](concepts.md) and [architecture](architecture.md): what you just set up, and how a change flows through it.
- [Security model](security-model.md): who may do what, and what Tenir does not protect against.
- [The `tenir` command line](reference/cli.md#tenir-onboard): every command, and every flag of `tenir onboard`.
- [Tenir in Slack](guides/slack.md) and [Tenir's console](guides/console.md): Tenir in your team's channels, and pages where everyone who can read the record sees what Tenir keeps.
