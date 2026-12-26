# Onboarding by hand

This page does by hand, one step after another, what `tenir onboard` does in the [quickstart](../quickstart.md): it takes you from a Kubernetes cluster and a registry of your own to an agent that Tenir runs and keeps, a task in a gVisor sandbox, with its scenario proven. It is for someone who wants to see what each step does, or to do one of them by hand. Each step names the step of `tenir onboard` that does it, by the name that `--until` takes: `tenir onboard --until record` stops once the record is made. The [concepts](../concepts.md) page has the words in one place.

> **Before you start.** This page has been run from start to finish once, with release 0.6.0, the keeper inside the cluster and the gate on a self-hosted runner, on a kind cluster with a local registry; `suite/gate/build.sh` runs it. Tenir's own suite runs every stage of it on a kind cluster too, with the keeper in the suite's own process. The page now starts from a cluster, a registry and a bucket of yours, as `tenir onboard` does. `tenir onboard` has run on GKE; these steps by hand have not been run there. [What this page does not show](#what-this-page-does-not-show) lists the gaps.

## What you need

| What | Version | Why |
| --- | --- | --- |
| A Kubernetes cluster | One you may install on, as a context of your kubeconfig, with about 6 CPUs and 8 GiB of memory free; any provider's, or kind, k3d or minikube on a laptop | Tenir and the platform it builds run there. |
| A registry, and a file of credentials that push to it | A path, such as `ghcr.io/acme/agents`, that the cluster's nodes can read themselves: public images, GKE with Artifact Registry, or an image credential provider on each k3s node. The file is a Docker configuration whose `auths` hold the credentials, or one line `<user>:<token>`. | The cluster pulls every image it runs from it, and the keeper checks the images in it. Agent Substrate's `atelet` pulls the sandboxes' images through the node's own credentials or anonymously, never through a pull secret. |
| A read-only file for the same registry | The same forms. Optional on a paid plan; on a free one, give it. | The keeper reads the registry with it, and the gate's workflow pulls Tenir's own image with it, and nothing else. Without it the push file serves, and the record's writers can read that. |
| A bucket for snapshots, and its credentials | A bucket in a store that Agent Substrate's object-store plugin speaks, as [its operator guide](https://github.com/agent-substrate/substrate/blob/v1.0.1/docs/guides/operator-install.md#snapshot-storage) lists. Its keys go in a Secret you make in `ate-system`; a store that the plugin reaches with the pods' own identity needs none. | Agent Substrate keeps its snapshots there |
| A tool that builds a Dockerfile, such as Podman | Any recent release | Builds the sample agent. `tenir onboard` needs none: it makes the image itself. |
| A Linux kernel on the cluster's nodes | 6.7 or newer, or 6.6.23 or newer in the 6.6 series | Agent Substrate's image cache needs overlayfs's `lowerdir+` option. `uname -r` on a node shows it; on a laptop, `docker run --rm alpine uname -r` does. |
| A default StorageClass | One that can make a 10 GiB volume for AX's PostgreSQL and one for Agent Substrate's, both ReadWriteOnce. Agent Substrate's is 500 GiB unless the charter's `databaseVolume` names another size or StorageClass. | The quota on the cluster's disks must allow them, which Tenir cannot check. If it does not, the volume is refused and the platform is not built: give `tenir preflight` and `tenir init` a smaller `--database-volume-size` or another `--database-storage-class`, make a StorageClass of a cheaper kind the default, or ask for a higher quota. Agent Substrate makes its volume once, on the platform's first build, so choose before then. `tenir preflight` names the class and its provisioner. |
| Memory pressure counters (PSI) in that kernel | On | Without them, Tenir does not learn that a run was killed for memory. `cat /proc/pressure/memory` on a node shows them, or says there is no such file. Rancher Desktop's VM has them off; a kernel that has them built in turns them on with `psi=1` on its command line. |
| A machine | amd64 or arm64 | The packs' images exist for these two |
| git, kubectl | kubectl for Kubernetes 1.36 or 1.37 | Agent Substrate v1.0.1 supports these two releases |
| Rust | 1.100.0; `rustup` installs it from `rust-toolchain.toml` | Builds `tenir` from source in step 1, unless you install a release |
| [`gh`](https://cli.github.com/), `jq` | | Creating the record repository and setting up the gate |
| A GitHub organisation or account | Any plan. A ruleset and a protected environment on a private repository need a paid plan; without them the keeper enforces the gate. | The record repository and the two GitHub apps |

About memory and CPU: the platform's pods request about 5 CPUs and 6 GiB. Agent Substrate requests 2.3 CPUs and 1.8 GiB, 2 CPUs of them for its database. AX and Tenir request about 0.4 CPU and 0.9 GiB, and Argo CD requests nothing. With the charter below, the worker pool adds three workers of 750m CPU and 1 GiB each. Kubernetes' own pods come on top, so a cluster with 4 CPUs cannot hold the pool. Pods that request nothing still use memory: Agent Substrate and AX used 3.0 to 3.2 GiB on a kind node. [How the upstream projects behave](../reference/upstream.md#agent-substrates-requests-as-tenir-installs-it) lists them.

The examples use these names; replace them with yours:

| Name | Stands for |
| --- | --- |
| `acme/record` | Your record repository on GitHub |
| `lab` | The cluster's name in the record; its kubectl context is `lab-context` |
| `registry.example.com/acme` | Your registry. Tenir pushes the images it builds under `registry.example.com/acme/agents`, with the Secret `acme-registry-push`, and the keeper reads it with `acme-registry-read`. Their credentials' files are `~/registry-push.json` and `~/registry-read.json`. |
| `acme-snapshots` | Your bucket, in an S3-compatible store at `https://objects.example.com` in the region `us-east-1`; its keys are in `~/snapshot-keys.env`, and go in the Secret `acme-snapshot-keys` |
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

## 2. Have a cluster, a registry and a bucket

> `tenir onboard` creates none of the three: it takes a context of your kubeconfig with `--context`, the registry with `--registry` and the Secrets you made for it with `--push-secret`, `--read-secret` and `--pull-secret`, and the bucket as Agent Substrate's settings with `--snapshot-setting`, `--snapshot-plugin-env` and `--snapshot-secret`. The registry's Secrets and the Secret of the bucket's keys are yours to make, as below; onboarding waits until they are there.

Check that you hold each, and that `kubectl` reaches the cluster through the context:

```bash
kubectl --context lab-context get nodes
```

Write the registry's credentials that may push to `~/registry-push.json`, as a Docker configuration, with the rights you choose to give:

```json
{"auths": {"registry.example.com": {"auth": "<base64 of user:token>"}}}
```

The cluster reads it from a Secret, so an entry left to `credsStore` or `credHelpers` on this machine does not reach it. If the registry has a token that can only pull, put it in `~/registry-read.json` the same way. Write the bucket's keys to `~/snapshot-keys.env`:

```text
AWS_ACCESS_KEY_ID=<access key>
AWS_SECRET_ACCESS_KEY=<secret key>
```

Keep both files readable by you alone: `chmod 600 ~/registry-*.json ~/snapshot-keys.env`.

Put the bucket's keys in a Secret in `ate-system`, where Agent Substrate's object-store plugin reads them. `kubectl` reads the file as plain `NAME=value` lines: it keeps quotes in a value and refuses a line that starts with `export`, so write it with neither. Its installer makes the namespace too, and keeps one you made first. Tenir never reads this Secret: the charter names it, and preflight checks that it is there.

```bash
kubectl --context lab-context create namespace ate-system
kubectl --context lab-context -n ate-system create secret generic acme-snapshot-keys --from-env-file=$HOME/snapshot-keys.env
```

Put the registry's credentials in Secrets in `tenir-system`, Tenir's namespace, where the keeper's wrap Jobs push with the first and the keeper reads the registry with the second. Tenir reads neither file and writes no registry Secret: the charter names them, and preflight checks that they are there. `tenir install` keeps a namespace you made first.

```bash
kubectl --context lab-context create namespace tenir-system
kubectl --context lab-context -n tenir-system create secret generic acme-registry-push \
  --type=kubernetes.io/dockerconfigjson --from-file=.dockerconfigjson=$HOME/registry-push.json
kubectl --context lab-context -n tenir-system create secret generic acme-registry-read \
  --type=kubernetes.io/dockerconfigjson --from-file=.dockerconfigjson=$HOME/registry-read.json
```

Without a read Secret, the keeper reads with the push Secret. A third Secret of the same kind, given to preflight with `--pull-secret`, is named on Tenir's service accounts in `tenir-system` for kubelet's pulls of Tenir's own images. Once a team has an agent, the Secret must also exist in `tenir-door` and in that team's runs namespace, as [the record's reference](../reference/record.md#registry) says.

The key needs no more rights than you choose to give it: one that may read and write that bucket alone is enough. A store that the plugin reaches with the pods' own identity needs no Secret: [Tenir on GKE](gke.md#snapshots-on-gcs) shows one way.

The cluster's nodes pull the images of sandboxes themselves: Agent Substrate's `atelet` uses the node's own credentials, or none, and never a pull secret. So the nodes must be able to read the registry: for example, it holds public images, or it is a cloud's registry that the nodes may read, or each node runs an image credential provider plugin. When the registry asks the nodes to sign in, give `tenir init` the provider's two paths on the nodes in step 4: `--image-credential-provider-config` is its config file and `--image-credential-provider-bin-dir` its plugins' folder. On GKE, for example, they are `/etc/srv/kubernetes/cri_auth_config.yaml` and `/home/kubernetes/bin`.

If you have no cluster and you are on a laptop, kind is one way to have one. Agent Substrate's script for the release that Tenir pins, `hack/create-kind-cluster.sh` in [agent-substrate/substrate](https://github.com/agent-substrate/substrate) at `v1.0.1`, turns on the features it needs, which a plain `kind create cluster` leaves off. It also needs Go 1.27, and still leaves you the registry and the bucket.

## 3. Check the cluster

> `tenir onboard discover` reports the same preflight among its findings, and `tenir onboard`'s step `preflight` stops on a requirement that is not met.

`tenir preflight` reads what the cluster offers and judges it against what the platform needs. It only reads. `--registry` names the registry path Tenir pushes the images it builds to, and `--push-secret` and `--read-secret` the Secrets you made for it. Preflight checks that each is in `tenir-system`, from its metadata alone, and asks the registry for a pull as anyone, which never decides. The snapshot flags give the bucket as Agent Substrate names it: preflight checks that `storage.snapshotLocation` is given and that the Secret is in `ate-system`, from its metadata alone. It asks the bucket nothing: the first snapshot that Agent Substrate writes shows that the store works.

```bash
FLAGS="--context lab-context --registry registry.example.com/acme/agents
  --push-secret acme-registry-push --read-secret acme-registry-read
  --snapshot-setting storage.snapshotLocation=s3://acme-snapshots/ --snapshot-secret acme-snapshot-keys"
tenir preflight $FLAGS
tenir preflight $FLAGS --json > preflight.json
```

Each requirement is `met`, `not met` or `unknown`, with where upstream states it. `agent-substrate/trust-bundle-projection` is `unknown`, because the API does not show feature gates; check that your cluster turns them on. `worker-pool/memory-pressure` is `unknown` too, because the API does not show whether the nodes' kernels count memory pressure: the table at the top says how to see it on a node. So are the two `default-storage-class` checks, `agent-substrate`'s and `ax`'s: the cluster has the class, and does not show whether the quota on its disks allows the volume. The last line of the report names each of these again. Anything `not met` makes `tenir preflight` exit with status 1: fix it before you go on. The report also says that no GitOps engine was found, so Tenir will install Argo CD.

Tenir installs gVisor, Agent Substrate and AX itself; do not install them by hand.

## 4. Write the record

> `tenir onboard`'s step `record` makes the same repository and its first commit through GitHub's API, as you, with `gh`'s token, with the gate's workflow as `tenir init` writes it, on GitHub's own runners.

The record is a Git repository that holds everything Tenir knows and everything it has done. Create it, private, and write its starting files. `--ops` names someone in the ops crew; repeat it for each.

```bash
gh repo create acme/record --private --clone
cd record
tenir init --cluster lab --ops avery --from-preflight ../preflight.json \
  --snapshot-setting storage.snapshotLocation=s3://acme-snapshots/ --snapshot-setting storage.bucketName=acme-snapshots \
  --snapshot-plugin-env ATE_STORAGE_BACKEND=s3 --snapshot-plugin-env AWS_ENDPOINT_URL=https://objects.example.com \
  --snapshot-plugin-env AWS_REGION=us-east-1 --snapshot-plugin-env AWS_S3_USE_PATH_STYLE=true \
  --snapshot-secret acme-snapshot-keys
```

`tenir init` writes the charter `charter/lab.yaml`, the gate's workflow, `CODEOWNERS` and a `README.md`. From the preflight report, the charter's `registry` names the registry and its Secrets: `registry: { wraps: registry.example.com/acme/agents, pushSecret: acme-registry-push, readSecret: acme-registry-read }`. With the snapshot flags, its `snapshotStorage` holds Agent Substrate's storage settings, its object-store plugin's environment and the name of the Secret, which Tenir passes on unchanged; the keys go in no file of the record. With the two flags of the nodes' image credential provider, `imageCredentialProvider` names its paths. With `--database-volume-size` or `--database-storage-class`, `databaseVolume` names the volume of Agent Substrate's database, which its installer makes on the platform's first build: a cloud's disk quota must allow its size, 500Gi by default.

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

The `draft` allocation is what a new workload runs with before Tenir has measured it. The smaller one here keeps the worker pool small. Then commit and push:

```bash
git add -A && git commit -m "The charter of lab" && git push origin HEAD:main
cd ..
```

[The record repository](../reference/record.md) describes every file and field.

## 5. Fill a mirror, if you want one

> `tenir onboard`'s step `images` pins Tenir's own image by its digest and, with `--mirror`, checks that the mirror holds every image; it copies nothing.

Without a mirror, every image the platform runs is pulled from where the release pins it, under its digest, and there is nothing to copy: skip this step. To have the cluster pull every pack image from a registry of yours instead, add its path to the charter's `registry` in step 4, such as `mirror: registry.example.com/acme/mirror`, and copy the images in, with credentials of yours that may push there. `tenir copy-images` copies every image this release runs: each image the packs pin, then Tenir's own image, each under its digest. It reads the credentials of `--registry-config`, as a file alone, for each registry, and when a registry refuses an image for want of them, it names the entry the file lacks.

Tenir's own images are published where anyone can read them without signing in:

```bash
tenir copy-images --to registry.example.com/acme/mirror --registry-config ~/registry-push.json
TENIR_IMAGE=$(tenir copy-images --to registry.example.com/acme/mirror --registry-config ~/registry-push.json \
  --json | jq -r .tenirImage)
echo "$TENIR_IMAGE"
```

Running it again copies nothing, so the second command only reads where Tenir's own image went.

On a machine that cannot reach where they are published, add `--from-layouts <folder>` to both commands: a folder that holds the images as files, as [Releasing](../contributing/releasing.md#tenirs-images-as-files) says. An image that the folder does not hold is read from its registry.

## 6. Set up the gate

> `tenir onboard`'s steps `verify-app`, `verify-install`, `tenir-app` and `tenir-install` are the four pages you click; its step `gate` does the guide's other steps. It starts no runner: its gate runs on GitHub's own runners, which read no image but Tenir's own, and it adds the ruleset only where the owner's plan allows one.

Every change to the record is a pull request, and the gate, the check `tenir/verify`, judges each one against the charter. Follow [Setting up the gate on GitHub](gate-setup.md) from its step 2; step 1 is done. When you finish, you have:

- the `tenir-verify` app installed on `acme/record`, with its key in the environment `tenir-verify` (a repository secret where the plan allows no environment) and its IDs in the repository's variables;
- the `tenir` app installed on `acme/record`, with its device flow on, and its App ID, Client ID, installation ID and private key file at hand;
- Tenir's bot named in the charter, if your `tenir` app's slug is not `tenir`;
- the ruleset `tenir-gate`, where the plan allows one, and a test pull request that showed the check comes from your `tenir-verify` app. Without a ruleset the keeper enforces the gate, and the test pull request still shows the check.

The check on GitHub reads no workload's image: the keeper checks them from inside the cluster. GitHub's runners read one image, Tenir's own, from the repository that the record's variable `TENIR_IMAGE_REPOSITORY` names, or `ghcr.io/tenir-dev/tenir`. The gate pulls it from there, never from your mirror: it runs on GitHub's runners, and the digest is the same. If that image, or your registry, asks for a sign-in that the workflow's own token cannot give, give the workflow read-only credentials, as the record's secret `TENIR_REGISTRY_AUTH`: the environment's where the plan has environments, else the repository's. If neither asks, skip this command.

```bash
gh secret set TENIR_REGISTRY_AUTH --repo acme/record --env tenir-verify < ~/registry-read.json
```

On a free plan, whoever can change the record's workflow can read that secret, so never put credentials that can push in it.

## 7. Install Tenir on the cluster

> `tenir onboard`'s step `install` applies the same manifests with the keeper's three Secrets already filled in, from its state and the apps' key files, then waits for the keeper: nothing is replaced or restarted by hand.

`tenir install` makes the bootstrap manifests: Argo CD, because the cluster has no GitOps engine, the keeper, and placeholders for the Secrets it expects. They are the only objects you apply by hand, and with `--apply` Tenir applies them for you, with your kubeconfig's credentials for the context you name: server-side, as Argo CD's manifests need, namespaces and Argo CD's resource definitions first, and the rest once the definitions are established. Without `--apply`, it prints them instead.

`--charter` reads the charter you wrote in step 4: the keeper reads the registry with the Secret its `registry` names, and its Jobs push with the push Secret. With a mirror, `--image "$TENIR_IMAGE"` gives the keeper its own image from there; without one, it runs the release's. Where pods reach the registry at another address than this machine does, `--registry-endpoint <registry>=<url>` names it. The registry's Secrets and the bucket's are the ones you made in step 2: Tenir writes none.

```bash
tenir install --cluster lab --record acme/record \
  --charter record/charter/lab.yaml --apply --context lab-context
```

Now replace the two placeholder Secrets on the cluster with the real ones. The keeper signs in to GitHub as the `tenir` app; Argo CD reads the record through the same app. Never put these values in the record repository.

```bash
APP_ID='<the tenir app ID>'
INSTALLATION_ID='<its installation ID>'
KEY='<the path of its private key file>'
VERIFY_APP_ID=$(gh variable get TENIR_VERIFY_APP_ID --repo acme/record)

kubectl --context lab-context -n tenir-system delete secret tenir-github-app
kubectl --context lab-context -n tenir-system create secret generic tenir-github-app \
  --from-literal=app-id="$APP_ID" \
  --from-literal=installation-id="$INSTALLATION_ID" \
  --from-file=private-key.pem="$KEY" \
  --from-literal=verify-app-id="$VERIFY_APP_ID"

kubectl --context lab-context -n argocd delete secret tenir-record-repository
kubectl --context lab-context -n argocd create secret generic tenir-record-repository \
  --from-literal=type=git \
  --from-literal=url=https://github.com/acme/record.git \
  --from-literal=githubAppID="$APP_ID" \
  --from-literal=githubAppInstallationID="$INSTALLATION_ID" \
  --from-file=githubAppPrivateKey="$KEY"
kubectl --context lab-context -n argocd label secret tenir-record-repository \
  argocd.argoproj.io/secret-type=repository
```

`tenir install --apply` leaves a Secret that is on the cluster already as it is, so running it again does not put the placeholders back. Start the keeper again so that it reads its credentials, and wait for it:

```bash
kubectl --context lab-context -n tenir-system rollout restart deployment/tenir-keeper
kubectl --context lab-context -n tenir-system rollout status deployment/tenir-keeper --timeout=5m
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

`tenir login` prints a page and a code; open the page, enter the code and approve. The sign-in stays in `~/.config/tenir`, readable by you alone. Set both variables in each shell that goes to this record: when `tenir onboard` sets up another cluster on this machine later, they tell its record and its sign-in from this one.

## 9. Declare a task

> `tenir onboard`'s step `sample` declares and accepts the same task, steps 9 and 10, in your name. It makes and pushes the sample's image itself, with no Docker or other builder.

Tenir's repository holds a sample agent with no model: it reads its goal, writes a result and exits. Its image carries labels that propose one scenario and how many of its runs must pass. Build it for your nodes' architecture, `linux/amd64` here, and push it to your registry with the same credentials:

```bash
podman build --platform linux/amd64 -t registry.example.com/acme/echo:1.0 tenir/fixtures/agents/echo
podman push --authfile ~/registry-push.json registry.example.com/acme/echo:1.0
```

Any other tool that builds a Dockerfile does too, such as Buildah or Docker.

Declare the image as team `growth`'s workload. `tenir declare` opens a pull request in your name, from the branch `declare/growth/echo`, that adds `workloads/growth/echo/workload.yaml`:

```bash
tenir declare registry.example.com/acme/echo:1.0 --team growth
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

The first accepted workload that needs a platform starts its build. The cluster holds nothing yet but what `tenir install` applied, so the keeper builds the whole platform in one pull request, "Build the platform on lab: 9 steps of 5 components": Argo CD, whose objects `tenir install` applied already, then Agent Substrate, Tenir itself as a component of the platform, the worker pool and AX. It lists each step in order with what it applies and its checks, the rights each component brings, and what the platform costs. Once it merges, Argo CD applies the steps in order, and the keeper checks each in turn once Argo CD has applied it. A second pull request then records every step's evidence in the changelog and ends the build. Agent Substrate's install is tried three times before its step fails. If a step fails, that pull request undoes the build instead, and a decision asks you whether to try again. Then the keeper places the workload, which brings team `growth`'s namespace, in a pull request of its own.

The charter that `tenir init` wrote asks ops about installs, reach and new teams, so the build and the placement wait for you. The gate judges each of the build's steps by its own class, and one approval covers them all. Watch them in a second terminal, through a port-forward to the keeper:

```bash
kubectl --context lab-context -n tenir-system port-forward svc/tenir-keeper 8080:8080
```

```bash
tenir status
```

For each pull request that waits for ops, read it and approve it on GitHub as `avery`. An approval starts no run of the gate, so on its next tick the keeper asks the gate to judge the pull request again, and on a later one merges it once the gate has passed.

If `tenir status` says that the commit of `Place growth/echo on lab` was refused because its image cannot be checked, the keeper could not read the registry, and the message says why. Correct the Secret that the keeper reads the registry with, `acme-registry-read` on this page. The keeper tries again every five minutes.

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

> `tenir onboard down` removes from the cluster what `tenir install --uninstall` lists, through the context onboarding installed Tenir through. The platform it built stays, and it says whether that is ready.

To take Tenir off the cluster, see [Uninstalling](uninstalling.md). The cluster, the registry and the bucket stay yours, and so do the record repository and the two GitHub apps, until you delete them.

## What this page does not show

What this page leaves out:

- **Every kind of cluster.** This page was run on one kind node, on one architecture, with a local registry and Agent Substrate's own snapshot store. Its steps now name your registry and bucket, but they have not been run by hand on another cluster. `tenir onboard` has run on one node and on two nodes of GKE, with a private registry, and on one node with an S3-compatible store in the cluster; more than two nodes are not shown. [The GKE guide](gke.md) records them.
- **A model.** The keeper that this page installs is not started with `--engine-model-secret`, so it runs no engine: it drafts from what it measures and from the image's labels, and explains nothing in words of its own.
- **Notifications.** The charter's `notify` sends decisions to webhooks; this page sets none.
- **Reach and credentials.** The sample agent reaches nothing. A workload that calls a model or an API needs the charter's `reach` and `credentials`, and ops to approve them: [your first workload](first-workload.md#4-a-workload-that-calls-a-model) shows how.
- **An existing GitOps engine.** This page lets Tenir install Argo CD. On a cluster that has Argo CD already, `tenir install --gitops argo-cd` leaves it as it is. Flux is not supported yet.
- **Upgrades.** See [Upgrading](upgrading.md).

## Next

- [Your first workload](first-workload.md): your team's own image, from a Dockerfile to a kept workload, then one that calls a model, and a new version.
- [Concepts](../concepts.md) and [architecture](../architecture.md): what you just set up, and how a change flows through it.
- [Security model](../security-model.md): who may do what, and what Tenir does not protect against.
- [The `tenir` command line](../reference/cli.md): every command.
- [Tenir in Slack](slack.md): Tenir in your team's channels, where people ask it and it tells them when something breaks.
- [Tenir's console](console.md): pages where everyone who can read the record sees what Tenir keeps, asks it, and starts runs.
