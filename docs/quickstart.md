# Quickstart

This page takes you from a Kubernetes cluster and a registry of your own to a sample task that Tenir runs and keeps there. Tenir creates neither: it installs itself on your cluster through a context of your kubeconfig. One line installs `tenir`. You make the registry's Secret, and the bucket's when its store takes keys. `tenir onboard` does the rest, with you or with your coding agent: you answer its questions and click four pages on GitHub. It is for someone trying Tenir for the first time; the [concepts](concepts.md) page has the words in one place.

To take each step yourself instead, follow [onboarding by hand](guides/onboarding-by-hand.md), which also says what `tenir onboard` does at each step.

## What you need

| What | Why |
| --- | --- |
| A Mac on arm64, or Linux on amd64 or arm64 | Tenir's releases are built for these three |
| A Kubernetes cluster you may install on, as a context of your kubeconfig, with about 6 CPUs and 8 GiB of memory free | Tenir and the platform it builds run there. Any cluster is one: a cloud's, k3s, or kind, k3d or minikube on a laptop. The platform's own pods request about 5 CPUs and 6 GiB; [How the upstream projects behave](reference/upstream.md#agent-substrates-requests-as-tenir-installs-it) lists them. |
| A default StorageClass that can make a 10 GiB volume, and Agent Substrate's database volume: 500 GiB unless you choose another size | AX's PostgreSQL claims 10 GiB, ReadWriteOnce, from the cluster's default StorageClass. Agent Substrate's bundled PostgreSQL claims 500 GiB, ReadWriteOnce, from the same class by default. The quota on the cluster's disks must allow them, which Tenir cannot check: if it does not, the volume is refused and the platform is not built. `tenir onboard --database-volume-size 100Gi` claims a smaller volume for Agent Substrate, and `--database-storage-class <class>` claims it from another StorageClass. Agent Substrate makes its volume once, on the platform's first build, so choose before then. Or make a StorageClass of a cheaper kind the default, or ask for a higher quota. |
| A Linux kernel 6.7 or newer, or 6.6.23 or newer in the 6.6 series, on the cluster's nodes | Agent Substrate's image cache needs overlayfs's `lowerdir+` option |
| A registry path, such as `registry.example.com/acme/agents`, that the cluster's pods can reach, and a Secret in `tenir-system` that may push to it | Tenir pushes the images it builds there, each team's wrapped image and the sample's, and the keeper checks the images in it. You make the Secret, of type `kubernetes.io/dockerconfigjson`, from a Docker configuration whose `auths` hold the credentials you choose to give; onboarding names it, `tenir-registry-push` unless you give `--push-secret`, and waits for it. The pack images come from where the release pins them, or from a mirror of yours with `--mirror`, which you fill yourself, such as with `tenir copy-images --to <mirror>`: they take 4.6 GB. |
| A read-only Docker configuration, when a registry asks for a sign-in | The gate's workflow on GitHub's runners pulls Tenir's own image, and nothing else, from where the release publishes it, which needs no sign-in. When that image, or your registry, asks for one, the step `gate` waits until you set the record's secret `TENIR_REGISTRY_AUTH` from this file, with the `gh secret set` command it prints. Give it read-only credentials: the record's writers can read them. |
| Nodes that read the registry themselves | Agent Substrate's `atelet` pulls sandbox images through the node's own credentials or anonymously, never through a pull secret: for example public images, a cloud's registry that its nodes may read, or an image credential provider on each node. When the registry asks the nodes to sign in, give `tenir onboard` the provider's two paths on the nodes, `--image-credential-provider-config` (its config file) and `--image-credential-provider-bin-dir` (its plugins' folder): on GKE, for example, `/etc/srv/kubernetes/cri_auth_config.yaml` and `/home/kubernetes/bin`. |
| A bucket for snapshots, and its credentials on the cluster | Agent Substrate keeps its snapshots there, through its object-store plugin; [its operator guide](https://github.com/agent-substrate/substrate/blob/v1.0.1/docs/guides/operator-install.md#snapshot-storage) says which stores it speaks. You give `tenir onboard` its settings, and make a Secret of its keys in `ate-system`, which onboarding names and waits for. A store that the plugin reaches with the pods' own identity needs no Secret: [Tenir on GKE](guides/gke.md) shows one way. |
| [`gh`](https://cli.github.com/), signed in, with the scopes `repo`, `read:org` and `workflow` | Creates the record repository and its gate, as you. `gh auth login` gives the first two, and `gh auth refresh -h github.com -s workflow` adds the third. |
| A GitHub account or organisation, on any plan | Holds the record. No paid plan and no runner of yours: the gate runs on GitHub's own runners, and the keeper enforces it on every account. Where the plan allows a ruleset on a private repository, onboarding adds one, so that GitHub enforces the gate too. |

On Google Kubernetes Engine, [Tenir on GKE](guides/gke.md) gives the tested cluster, registry and files, ready to copy.

`tenir onboard discover`, in step 2, reports what [`tenir preflight`](reference/cli.md#tenir-preflight) finds on the cluster, and reads the registry, and it says what to change. The step `preflight` of `tenir onboard` then checks each requirement, the settings for snapshots and their Secret too, and stops on one that is not met. It does not need the kernel's memory pressure counters (PSI), but without them Tenir does not learn that a run was killed for memory. Rancher Desktop's VM has them off; [onboarding by hand](guides/onboarding-by-hand.md#what-you-need) says how to see them.

Nothing else: `tenir onboard` needs no Docker, Go, Rust, `kubectl`, `crane` or `jq`, and runs no runner of yours. You make the registry's and the bucket's Secrets yourself, with `kubectl` or any tool that writes a Secret.

## 1. Install Tenir

```bash
curl -fsSL https://dl.tenir.dev/install.sh | bash
```

It downloads the newest release's archive for this machine, checks it against the release's `SHA256SUMS`, and installs `tenir` into `/usr/local/bin` when you may write there, or into `~/.local/bin`. It needs no GitHub sign-in, and asks nothing. It ends by naming the next command, and says so when the folder it chose is not on your `PATH`.

## 2. See what onboarding will do

```bash
tenir onboard discover --context <your-context> --registry <your-registry>
```

It reads the machine, GitHub, your cluster through the context and the registry, and changes nothing. Without `--context`, it reads your kubeconfig's current context. It prints what it found, then the plan to "kept": each step, and whether `tenir` does it, it is a page for you to click, or it is a choice made for you that a flag changes, such as `--owner` for the record's owner and `--cluster` for the cluster's name in the record. A finding that is missing says how to fix it.

## 3. Onboard

First put the registry's push credentials in a Secret in `tenir-system`, from a Docker configuration whose `auths` hold them, with the rights you choose to give:

```bash
kubectl --context <your-context> create namespace tenir-system
kubectl --context <your-context> -n tenir-system create secret generic tenir-registry-push \
  --type=kubernetes.io/dockerconfigjson --from-file=.dockerconfigjson=<Docker configuration>
```

For a bucket in an S3-compatible store, also put its keys in a Secret in `ate-system`, from a file of two lines, `AWS_ACCESS_KEY_ID=` and `AWS_SECRET_ACCESS_KEY=`. Write them as plain `NAME=value` lines, with no quotes and no `export`: `kubectl` keeps quotes in a value and refuses a line that starts with `export`.

```bash
kubectl --context <your-context> create namespace ate-system
kubectl --context <your-context> -n ate-system create secret generic snapshot-keys --from-env-file=<keys file>
```

Then give onboarding the bucket as Agent Substrate names it, and the Secret:

```bash
tenir onboard --context <your-context> --registry <your-registry> \
  --snapshot-setting storage.snapshotLocation=s3://<bucket>/ --snapshot-setting storage.bucketName=<bucket> \
  --snapshot-plugin-env ATE_STORAGE_BACKEND=s3 --snapshot-plugin-env AWS_ENDPOINT_URL=<url> \
  --snapshot-plugin-env AWS_REGION=<region> --snapshot-plugin-env AWS_S3_USE_PATH_STYLE=true \
  --snapshot-secret snapshot-keys
```

Tenir passes these on to Agent Substrate unchanged, and never reads either Secret. Without one, the step `preflight` prints the `kubectl` commands that make it and waits. `--read-secret <name>` names another Secret that the keeper reads the registry with, `--pull-secret <name>` one that Tenir's service accounts name for kubelet's pulls of Tenir's own images, and `--mirror <path>` a mirror that every pack image is pulled from: you copy the images in, and onboarding checks that they are there. `--kubeconfig <file>` names a kubeconfig other than the default. [The reference](reference/cli.md#tenir-onboard) has every flag.

It runs the plan's steps in order, and keeps the context, the registry, its Secrets' names and the settings for snapshots for the runs after. It pins Tenir's own image by its digest before it tries the gate, and with `--mirror` checks that the mirror holds every image the release runs; it copies nothing. Before its first change on each side it asks once: before it installs Tenir on your cluster, and before it creates the record repository on GitHub. Later it asks twice more, in your name as ops: to approve the platform's first build, and to approve the sample task's placement, the two pull requests that the charter asks ops about. `--yes` answers the first two questions beforehand, and `--approve build,placement` the last two.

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

- A private record repository on GitHub, `<owner>/tenir-record` unless you named another with `--record`. It holds the charter, the platform and every step's evidence, behind the gate: the two apps, the environment `tenir-verify`, and the ruleset `tenir-gate` where the plan allows one.
- Your cluster, `tenir` in the record unless you named it otherwise with `--cluster`. On it are Argo CD and the keeper, which `tenir onboard` installed, and Agent Substrate, Tenir as a component of the platform, the worker pool and AX, which the keeper built in a pull request that the gate judged and you approved.
- The sample task `echo`, declared for the team `growth`, placed and kept: its scenario proven, with the evidence in the record's changelog.
- `tenir` working from any new shell, with nothing to export: onboarding keeps the record's name, the apps' IDs and the keeper's address beside your sign-in.

```bash
tenir status growth/echo
tenir run growth/echo
tenir runs growth/echo
```

`tenir status growth/echo` shows the workload's card: what Tenir keeps true and what the workload may use. `tenir run` starts a run now, and `tenir runs` lists the recent ones with their exit codes.

`tenir onboard down` takes Tenir off your cluster. The platform it built stays, with the registry and the record, and `tenir onboard` puts Tenir back. [Uninstalling](guides/uninstalling.md) says how to remove everything.

### A second cluster

Onboard it under a name of its own, through its own context:

```bash
tenir onboard --cluster prod --owner <another-owner> --context <its-context> --registry <your-registry>
```

Its record and its two apps need an owner on GitHub that has none of them yet, such as a second organisation: the apps are named after their owner, and the first cluster needs the ones it has.

Your commands go on meaning the first cluster, and the end of the second onboarding says so. `tenir status --cluster prod` names the second for one command, `tenir use prod` makes it the one that a command goes to when it names none, and `tenir whoami` lists what this machine knows. [Which cluster a command goes to](reference/cli.md#which-cluster-a-command-goes-to) has the rule.

## Next

- [Your first workload](guides/first-workload.md): your team's own image, from a Dockerfile to a kept workload, then one that calls a model, and a new version.
- [Your first agent](guides/first-agent.md): an image that serves HTTP, declared as an agent and called by pods in your cluster.
- [Tenir on Google Kubernetes Engine](guides/gke.md): the setup that was tested on GKE, step by step, and an upgrade.
- [Onboarding by hand](guides/onboarding-by-hand.md): each step that `tenir onboard` takes, done yourself, and [what it does not show](guides/onboarding-by-hand.md#what-this-page-does-not-show): a real cluster, a model, notifications, reach and credentials.
- [Concepts](concepts.md) and [architecture](architecture.md): what you just set up, and how a change flows through it.
- [Security model](security-model.md): who may do what, and what Tenir does not protect against.
- [The `tenir` command line](reference/cli.md#tenir-onboard): every command, and every flag of `tenir onboard`.
- [Tenir in Slack](guides/slack.md) and [Tenir's console](guides/console.md): Tenir in your team's channels, and pages where everyone who can read the record sees what Tenir keeps.
