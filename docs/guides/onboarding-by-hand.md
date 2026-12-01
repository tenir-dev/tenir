# Onboarding by hand

This page does by hand, one step after another, what `tenir onboard` does in the [quickstart](../quickstart.md): it takes you from a Kubernetes cluster and a registry of your own to an agent that Tenir runs and keeps, a task in a gVisor sandbox, with its scenario proven. It is for someone who wants to see what each step does, or to do one of them by hand. Each step names the step of `tenir onboard` that does it, by the name that `--until` takes: `tenir onboard --until record` stops once the record is made. The [concepts](../concepts.md) page has the words in one place.

> **Before you start.** This page has been run from start to finish once, with release 0.6.0, the keeper inside the cluster and the gate on a self-hosted runner, as a kind registry on a laptop needed then; `suite/gate/build.sh` runs it. Tenir's own suite runs every stage of it on a kind cluster too, with the keeper in the suite's own process. [What this page does not show](#what-this-page-does-not-show) lists the other gaps.

## What you need

| What | Version | Why |
| --- | --- | --- |
| A Kubernetes cluster | One you may install on, with about 6 CPUs and 8 GiB of memory free; any provider's, or kind, k3d or minikube on a laptop | Tenir and the platform it builds run there. Step 2 shows one way to have a cluster on a laptop. |
| A registry | A path, such as `ghcr.io/acme/agents`, that the cluster's nodes and GitHub's runners can read | The cluster pulls every image it runs from it, and the gate checks the images in it |
| An S3-compatible bucket | | Agent Substrate keeps its snapshots there |
| Docker | Any recent release | Builds the sample agent; on a laptop, it also runs a kind node |
| A Linux kernel in Docker's VM or host | 6.7 or newer, or 6.6.23 or newer in the 6.6 series | Agent Substrate's image cache needs overlayfs's `lowerdir+` option. `docker run --rm alpine uname -r` shows it. |
| Memory pressure counters (PSI) in that kernel | On | Without them, Tenir does not learn that a run was killed for memory. `docker run --rm alpine cat /proc/pressure/memory` shows them, or says there is no such file. Rancher Desktop's VM has them off; a kernel that has them built in turns them on with `psi=1` on its command line. |
| A machine | amd64 or arm64 | The packs' images exist for these two |
| Go | 1.27 | Agent Substrate's kind script builds kind v0.33.0 with `go tool` |
| git, kubectl | kubectl for Kubernetes 1.36 or 1.37 | Agent Substrate v1.0.0 supports these two releases |
| Rust | 1.100.0; `rustup` installs it from `rust-toolchain.toml` | Builds `tenir` from source in step 1, unless you install a release |
| [`gh`](https://cli.github.com/), `jq` | | Creating the record repository and setting up the gate |
| A GitHub organisation or account | Any plan. A ruleset and a protected environment on a private repository need a paid plan; without them the keeper enforces the gate. | The record repository and the two GitHub apps |

About memory and CPU: with Agent Substrate and AX on one kind node, Tenir measured 3.0 to 3.2 GiB of memory in use, and requests of 1.8 CPUs and 2.6 GiB. They were taken with Docker given 12 CPUs and 7.75 GiB, and leave out Argo CD, the keeper and the runs. With the charter below, the worker pool adds three workers of 750m CPU and 768 MiB each. Those requests alone come to more than 4 CPUs, before Argo CD and Kubernetes' own pods, so a Docker with 4 CPUs cannot hold the pool. Give it more. The [measurements of the upstream projects](../reference/upstream.md#resources-on-one-kind-node) have the details, including Docker's disk: 18 GB, of which 10 GB were build images that this page does not make.

The examples use these names; replace them with yours:

| Name | Stands for |
| --- | --- |
| `acme/record` | Your record repository on GitHub |
| `lab` | The cluster, in the record and in kind; its kubectl context is `kind-lab` |
| `avery` | Your GitHub login, as ops |
| `alice`, `bob` | The GitHub logins of team `growth`. One person may be both ops and in a team: to follow this page alone, use your own login for `avery` and write `growth: [<your login>]`. |

Every `kubectl` command names its context, so nothing reaches another cluster by mistake. Step 1 makes a working directory; run the commands there, unless a step changes into another one.

## 1. Get Tenir

Build the `tenir` binary from source:

```bash
mkdir tenir-quickstart && cd tenir-quickstart
git clone https://github.com/tenir-dev/tenir.git
(cd tenir && cargo build --release -p tenir)
export PATH="$PWD/tenir/target/release:$PATH"
tenir --version
```

Or install a release with the [quickstart](../quickstart.md#1-install-tenir)'s line: releases are built for Linux on amd64 and arm64 and for macOS on arm64.

## 2. Have a cluster

> `tenir onboard` creates no cluster: it takes one you have, through a context of your kubeconfig, such as this one with `--context kind-lab`, and the registry the cluster pulls from with `--registry`.

Use a cluster you have, and skip to step 3. The rest of this step is one way to have one on a laptop, with kind. Agent Substrate needs Kubernetes features that a plain `kind create cluster` leaves off: `ClusterTrustBundle`, `ClusterTrustBundleProjection` and `PodCertificateRequest`, with the `certificates.k8s.io/v1beta1` API. Agent Substrate's own script turns them on, and also starts a local registry, `kind-registry`, that the nodes pull from at `localhost:5001` without signing in. Use the script from the release that Tenir pins:

```bash
git clone --depth 1 --branch v1.0.0 https://github.com/agent-substrate/substrate.git
(cd substrate && KIND_CLUSTER_NAME=lab hack/create-kind-cluster.sh)
kubectl --context kind-lab get nodes
```

The script deletes a kind cluster called `lab` first, if there is one.

## 3. Check the cluster

> `tenir onboard discover` reports the same preflight among its findings, and `tenir onboard`'s step `preflight` stops on a requirement that is not met.

`tenir preflight` reads what the cluster offers and judges it against what every pack in this release needs. It only reads. `--registry` names the registry path that will hold the images Tenir runs; on kind, it has to be one that a worker can read without signing in, which the kind registry is.

```bash
tenir preflight --context kind-lab --registry localhost:5001/acme
tenir preflight --context kind-lab --registry localhost:5001/acme --json > preflight.json
```

Each requirement is `met`, `not met` or `unknown`, with where upstream states it. `agent-substrate/trust-bundle-projection` is `unknown`, because the API does not show feature gates; the script turned it on. `worker-pool/memory-pressure` is `unknown` too, because the API does not show whether the nodes' kernels count memory pressure: the table at the top says how to see it. Anything `not met` makes `tenir preflight` exit with status 1: fix it before you go on. The report also says that no GitOps engine was found, so Tenir will install Argo CD.

Tenir installs gVisor, Agent Substrate and AX itself; do not install them by hand.

## 4. Write the record

> `tenir onboard`'s step `record` makes the same repository and its first commit through GitHub's API, as you, with `gh`'s token, with the gate's workflow as `tenir init` writes it, on GitHub's own runners.

The record is a Git repository that holds everything Tenir knows and everything it has done. Create it, private, and write its starting files. `--ops` names someone in the ops crew; repeat it for each.

```bash
gh repo create acme/record --private --clone
cd record
tenir init --cluster lab --ops avery --from-preflight ../preflight.json
```

`tenir init` writes the charter `charter/lab.yaml`, the gate's workflow, `CODEOWNERS` and a `README.md`. From the preflight report, the charter's `mustReuse` names the registry: `mustReuse: { registry: localhost:5001/acme }`.

The charter says what may run on the cluster, each team's share, and what Tenir may do alone, must ask about, or must never do. Read it, then give it a team and the team a share. Edit `charter/lab.yaml` so that `people` and `allocations` read:

```yaml
people:
  ops: [avery]
  teams:
    growth: [alice, bob]
```

```yaml
allocations:
  growth: { cpu: "1", memory: 1Gi, atOnce: 1 }
  draft: { cpu: 500m, memory: 512Mi, atOnce: 1, expiresAfter: 72h }
```

The `draft` allocation is what a new workload runs with before Tenir has measured it. The smaller one here keeps the worker pool within a laptop's Docker. Then commit and push:

```bash
git add -A && git commit -m "The charter of lab" && git push origin HEAD:main
cd ..
```

[The record repository](../reference/record.md) describes every file and field.

## 5. Set up the gate

> `tenir onboard`'s steps `verify-app`, `verify-install`, `tenir-app` and `tenir-install` are the four pages you click; its step `gate` does the guide's other steps. It starts no runner: its gate runs on GitHub's own runners, so the registry you name must be one they can read, and it adds the ruleset only where the owner's plan allows one.

Every change to the record is a pull request, and the gate, the check `tenir/verify`, judges each one against the charter. Follow [Setting up the gate on GitHub](gate-setup.md) from its step 2; step 1 is done. When you finish, you have:

- the `tenir-verify` app installed on `acme/record`, with its key in the environment `tenir-verify` (a repository secret where the plan allows no environment) and its IDs in the repository's variables;
- the `tenir` app installed on `acme/record`, with its device flow on, and its App ID, Client ID, installation ID and private key file at hand;
- Tenir's bot named in the charter, if your `tenir` app's slug is not `tenir`;
- the ruleset `tenir-gate`, where the plan allows one, and a test pull request that showed the check comes from your `tenir-verify` app. Without a ruleset the keeper enforces the gate, and the test pull request still shows the check.

The gate checks every image that a pull request places, in the charter's registry, from GitHub's own runners. A registry they can read, such as `ghcr.io`, needs nothing more. A registry on your machine, such as the kind registry at `localhost:5001`, they cannot reach, so they fail the workload's placement closed: its check says that the image "cannot be checked". Only then, run the gate's job on a [self-hosted runner](https://docs.github.com/en/actions/hosting-your-own-runners/managing-self-hosted-runners/adding-self-hosted-runners) on this machine, added to `acme/record` alone:

- In `.github/workflows/tenir-verify.yml`, set `runs-on: self-hosted`, and add `--network host` to the `docker run` that runs `verify`, so that the gate's container reaches the registry. Only ops change the gate, so the gate waits for an approval from ops on this pull request.
- On macOS, start the runner with a `DOCKER_CONFIG` of its own that already holds an entry, and with `GIT_CONFIG_NOSYSTEM=1`. Otherwise its first `docker login` and `git fetch` wait on the keychain.

## 6. Copy the images

> `tenir onboard`'s step `images` makes the same copy.

Because the charter names a registry, every image the platform runs is pulled from there, under the same digest, so a cluster pulls only from the registry its owners chose. `tenir copy-images` copies every image this release runs into the kind registry: Tenir's own image, then each image the packs pin, each under its digest. It uses your Docker credentials for each registry, as `docker pull` does, and when a registry refuses an image for want of them, it names the `docker login` to run. Run it with the `docker` that your shell runs: on a Mac with two Dockers, the other one's keychain helper cannot read the sign-in without asking, as [its reference](../reference/cli.md#tenir-copy-images) says. Running it again copies nothing, so the second line below only reads where Tenir's own image went:

```bash
tenir copy-images --to localhost:5001/acme
TENIR_IMAGE=$(tenir copy-images --to localhost:5001/acme --json | jq -r .tenirImage)
echo "$TENIR_IMAGE"
```

## 7. Install Tenir on the cluster

> `tenir onboard`'s step `install` applies the same manifests with the keeper's three Secrets already filled in, from its state and the apps' key files, then waits for the keeper: nothing is replaced or restarted by hand.

`tenir install` makes the bootstrap manifests: Argo CD, because the cluster has no GitOps engine, the keeper, and placeholders for the Secrets it expects. They are the only objects you apply by hand, and with `--apply` Tenir applies them for you, with your kubeconfig's credentials for the context you name: server-side, as Argo CD's manifests need, namespaces and Argo CD's resource definitions first, and the rest once the definitions are established. Without `--apply`, it prints them instead.

On a kind cluster with the kind registry, the keeper also needs the kind cluster's name, for Agent Substrate's installer, and the address at which pods reach the kind registry, which the cluster's nodes and the keeper know by different names. `--image` gives it its own image from the kind registry, which the nodes pull without signing in:

```bash
tenir install --cluster lab --repository https://github.com/acme/record.git \
  --kind-cluster lab --registry-endpoint localhost:5001=http://kind-registry:5000 \
  --image "$TENIR_IMAGE" --apply --context kind-lab
```

Now replace the two placeholder Secrets on the cluster with the real ones. The keeper signs in to GitHub as the `tenir` app; Argo CD reads the record through the same app. Never put these values in the record repository.

```bash
APP_ID='<the tenir app ID>'
INSTALLATION_ID='<its installation ID>'
KEY='<the path of its private key file>'
VERIFY_APP_ID=$(gh variable get TENIR_VERIFY_APP_ID --repo acme/record)

kubectl --context kind-lab -n tenir-system delete secret tenir-github-app
kubectl --context kind-lab -n tenir-system create secret generic tenir-github-app \
  --from-literal=app-id="$APP_ID" \
  --from-literal=installation-id="$INSTALLATION_ID" \
  --from-file=private-key.pem="$KEY" \
  --from-literal=verify-app-id="$VERIFY_APP_ID"

kubectl --context kind-lab -n argocd delete secret tenir-record-repository
kubectl --context kind-lab -n argocd create secret generic tenir-record-repository \
  --from-literal=type=git \
  --from-literal=url=https://github.com/acme/record.git \
  --from-literal=githubAppID="$APP_ID" \
  --from-literal=githubAppInstallationID="$INSTALLATION_ID" \
  --from-file=githubAppPrivateKey="$KEY"
kubectl --context kind-lab -n argocd label secret tenir-record-repository \
  argocd.argoproj.io/secret-type=repository
```

The keeper also expects the Secret `tenir-registry-push`, the credential its wrap Jobs push to the charter's registry with. The kind registry needs none, so it holds an empty one:

```bash
kubectl --context kind-lab -n tenir-system create secret generic tenir-registry-push \
  --type=kubernetes.io/dockerconfigjson --from-literal=.dockerconfigjson='{"auths":{}}'
```

`tenir install --apply` leaves a Secret that is on the cluster already as it is, so running it again does not put the placeholders back. Start the keeper again so that it reads its credentials, and wait for it:

```bash
kubectl --context kind-lab -n tenir-system rollout restart deployment/tenir-keeper
kubectl --context kind-lab -n tenir-system rollout status deployment/tenir-keeper --timeout=5m
```

## 8. Sign in

> Installing Tenir's app in `tenir onboard`'s step `tenir-install` signs you in, and its step `context` keeps the record, the IDs and the keeper's address beside the sign-in, so nothing is exported.

People act as themselves, through the `tenir` app's device flow. What you may do comes from the charter's `people`.

```bash
export TENIR_GITHUB_CLIENT_ID='<the tenir app Client ID>'
export TENIR_RECORD_REPOSITORY=acme/record
tenir login
tenir whoami
```

`tenir login` prints a page and a code; open the page, enter the code and approve. The sign-in stays in `~/.config/tenir/login.json`, readable by you alone.

## 9. Declare a task

> `tenir onboard`'s step `sample` declares and accepts the same task, steps 9 and 10, in your name.

Tenir's repository holds a sample agent with no model: it reads its goal, writes a result and exits. Its image carries labels that propose one scenario and how many of its runs must pass. Build it and push it to the kind registry:

```bash
docker build -t localhost:5001/acme/echo:1.0 tenir/fixtures/agents/echo
docker push localhost:5001/acme/echo:1.0
```

Declare the image as team `growth`'s workload. `tenir declare` opens a pull request in your name, from the branch `declare/growth/echo`, that adds `workloads/growth/echo/workload.yaml`:

```bash
tenir declare localhost:5001/acme/echo:1.0 --team growth
```

The keeper picks the declaration up, drafts the rest of the file, and posts it in a comment on the pull request, its card: the image pinned by digest, a finish time, an allocation, and the scenario the image's labels propose. On a cluster that has no platform yet, there is nowhere to try the image, so the draft rests on reading it alone, and the allocation is the charter's `draft` one. Tenir pushes nothing onto your pull request. Read the draft in the card, under its drafted files; if you want something else, change the file in the pull request yourself.

## 10. Accept it

```bash
export TENIR_VERIFY_APP_ID=$(gh variable get TENIR_VERIFY_APP_ID --repo acme/record)
tenir accept growth/echo
```

`tenir accept` commits Tenir's draft from the card to the declaration's pull request in your name, approves it, and merges it once the gate has passed on it. It commits only what the pull request does not have yet: a file you changed after the card stays as you left it. The commit starts the gate again, and `tenir accept` waits for its verdict on the new head, usually under a minute, then merges. If the gate fails the pull request, `tenir accept` prints the gate's report and exits with status 1, and the pull request stays open. It needs the `tenir-verify` app's ID to read the gate's check; the variable above gives it.

## 11. Approve the platform build

> `tenir onboard`'s steps `build` and `placement` are these two approvals: it asks for each once, or `--approve build,placement` gives them beforehand.

The first accepted workload that needs a platform starts its build. The cluster holds nothing yet but what `tenir install` applied, so the keeper builds the whole platform in one pull request, "Build the platform on lab: 9 steps of 5 components": Argo CD, whose objects `tenir install` applied already, then Agent Substrate, Tenir itself as a component of the platform, the worker pool and AX. It lists each step in order with what it applies and its checks, the rights each component brings, and what the platform costs. Once it merges, Argo CD applies the steps in order, and the keeper checks each in turn once Argo CD has applied it. A second pull request then records every step's evidence in the changelog and ends the build. If a step fails, that pull request undoes the build instead, and a decision asks you whether to try again. Then the keeper places the workload, which brings team `growth`'s namespace, in a pull request of its own.

The charter that `tenir init` wrote asks ops about installs, reach and new teams, so the build and the placement wait for you. The gate judges each of the build's steps by its own class, and one approval covers them all. Watch them in a second terminal, through a port-forward to the keeper:

```bash
kubectl --context kind-lab -n tenir-system port-forward svc/tenir-keeper 8080:8080
```

```bash
tenir status
```

For each pull request that waits for ops, read it and approve it on GitHub as `avery`. An approval starts no run of the gate, so on its next tick the keeper asks the gate to judge the pull request again, and on a later one merges it once the gate has passed.

If the check on `Place growth/echo on lab` says that its image cannot be checked, the gate cannot reach the registry: see step 5.

## 12. Kept

> `tenir onboard`'s step `kept` waits for the same.

Once the workload is placed, the keeper wraps its image with AX's runner, runs its scenario as many times as its pass rule says, and records the evidence. When the scenario passes, the workload is kept.

```bash
tenir status growth/echo
tenir run growth/echo
tenir runs growth/echo
```

`tenir status growth/echo` shows the workload's card: what Tenir keeps true and what the workload may use. `tenir run` starts a run now, and `tenir runs` lists the recent ones with their exit codes.

From then on, Tenir keeps it. When a promise stops holding, Tenir says why on the workload's card, repairs what the charter lets it repair alone, and opens a decision for the crew that owns the rest. `tenir status` lists open decisions; `tenir decide <id> <option>` answers one. A decision about a refused host needs no answer once a later run is not refused, for instance after ops add the host to the reach: Tenir withdraws it, and says why.

## Clean up

If you made the cluster with the kind script in step 2, delete it as below; a cluster you brought stays as it is.

> `tenir onboard down` removes from the cluster what `tenir install --uninstall` lists, through the context onboarding installed Tenir through. It deletes no cluster: the cluster, its registry and what the platform built stay.

```bash
(cd substrate && hack/kind.sh delete cluster --name lab)
```

The registry container `kind-registry`, if step 2 started it, stays, because other kind clusters may share it. Remove it with `docker rm -f kind-registry` if nothing else uses it. The record repository and the two GitHub apps stay on GitHub until you delete them. To take Tenir off a cluster you keep, see [Uninstalling](uninstalling.md).

## What this page does not show

What this page leaves out:

- **Every kind of cluster.** This page was run on one kind node, on one architecture, with an open local registry and Agent Substrate's own snapshot store. A cluster with private registries, S3 snapshot storage or more than one node is not shown.
- **A model.** The keeper that this page installs is not started with `--engine-model-secret`, so it runs no engine: it drafts from what it measures and from the image's labels, and explains nothing in words of its own.
- **Notifications.** The charter's `notify` sends decisions to webhooks; this page sets none.
- **Reach and credentials.** The sample agent reaches nothing. A workload that calls a model or an API needs the charter's `reach` and `credentials`, and ops to approve them.
- **An existing GitOps engine.** This page lets Tenir install Argo CD. On a cluster that has Argo CD already, `tenir install --gitops argo-cd` leaves it as it is. Flux is not supported yet.
- **Upgrades.** See [Upgrading](upgrading.md).

## Next

- [Concepts](../concepts.md) and [architecture](../architecture.md): what you just set up, and how a change flows through it.
- [Security model](../security-model.md): who may do what, and what Tenir does not protect against.
- [The `tenir` command line](../reference/cli.md): every command.
- [Tenir in Slack](slack.md): Tenir in your team's channels, where people ask it and it tells them when something breaks.
- [Tenir's console](console.md): pages where everyone who can read the record sees what Tenir keeps, asks it, and starts runs.
