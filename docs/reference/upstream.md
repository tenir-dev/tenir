# How the upstream projects behave

Tenir builds on [Agent Substrate](https://github.com/agent-substrate/substrate) and [AX](https://github.com/google/ax). Some of what Tenir relies on is not written in their documentation, so Tenir measured it on a running cluster before depending on it. This page records those measurements. Packs and code cite its sections by name.

Unless a section says otherwise, the measurements were taken with Agent Substrate v1.0.0 (commit `b34fbee74290`) and AX at commit `68877621f9e2`, on one kind node (`kindest/node:v1.37.0`, Kubernetes 1.37.0, containerd 2.3.4, arm64) with 12 CPUs and 7.75 GiB of memory given to Docker.

Tenir pins Agent Substrate v1.0.1 now, and the measurements were not repeated on it. v1.0.1 changes the router, the egress gateway and the credential provider. The API server, the controller, the node agent and the worker have the same source as at v1.0.0, and so do the API's definitions and the database schema. On one GKE node, an upgrade from v1.0.0 to v1.0.1 left the database's schema numbers as they were. The backup taken before it held 22 tables. [Upgrading](../guides/upgrading.md#an-upgrade-on-gke) gives the order and the times.

## Resources on one kind node

AX's own kind setup (`make e2e-setup`) brings gVisor, Agent Substrate and AX up on one kind node without changes, and AX's end-to-end suite passes there with its default four workers.

| What | Measured |
| --- | --- |
| Requests on the node | 1810m CPU and 2626 MiB of memory. Limits add up to 4 CPU and 5716 MiB. |
| Memory in use | 3.0 to 3.2 GiB. |
| CPU in use | 0.3 to 0.5 of a core while idle. |
| Disk | 18 GB of Docker's disk: 11.75 GB of images, of which 10 GB are build images that can be reclaimed, and 5.6 GB of volumes. |
| Pods | 32: 12 in `ate-system`, 8 in `ax-system`, 8 in `kube-system`, 3 in `otel-system`, 1 in `podcertificate-controller-system` and 1 in `local-path-storage`. |

AX's workers carry no CPU or memory requests in AX's own `WorkerPool`; only `atelet` (50m, 128 MiB), the two PostgreSQL servers and `ax-server` request anything. Agent Substrate's kind setup also installs an observability stack in `otel-system` (Jaeger, the OpenTelemetry collector and Prometheus), which is part of the figures above.

Agent Substrate's kind setup trims its PostgreSQL to fit a laptop. Tenir installs Agent Substrate without that setup on every cluster, kind included, so its install requests more, as the next section shows.

## Agent Substrate's requests as Tenir installs it

Tenir's installer runs `ate-setup deploy` without the kind setup on every cluster. It applies Agent Substrate v1.0.1's base manifests with Tenir's patch, the bundled PostgreSQL, the egress gateway and the pod certificate controller. The requests below are read from those manifests, not measured on a cluster.

| Pod | CPU | Memory |
| --- | --- | --- |
| `postgres`, the database, with its `tls-reloader` | 2010m | 1056 MiB |
| `atenet-egress`, the egress gateway | 200m | 512 MiB |
| `atelet`, on each node: `atelet` and `objectstore-plugin`, 50m and 128 MiB each | 100m | 256 MiB |
| The API server, the controller, the identity server, the router and the pod certificate controller | none | none |
| Agent Substrate, on one node | 2310m | 1824 MiB |

Upstream's base gives the database 2 CPUs, since it uses several cores under load; its kind setup shrinks that for a CI runner. The Agent Substrate pack's `room` requirement is these requests.

The rest of the platform requests:

| Part | CPU | Memory |
| --- | --- | --- |
| AX: its PostgreSQL and `ax-server`, the AX pack's `room` | 200m | 384 MiB |
| Tenir: the keeper, and the agent, the console and Slack when they are on, the Tenir pack's `room` | up to 190m | up to 576 MiB |
| Argo CD | none | none |
| The worker pool of `tenir onboard`'s charter: three workers of 750m and 1 GiB | 2250m | 3072 MiB |
| The platform, with Agent Substrate | 4950m | about 5.7 GiB |

`tenir preflight` adds these up and reports them as one requirement, `platform/room`, with the worker pool that the charter's allocations make room for, or, without a charter, the pool's one worker for AX's canary. What runs already is not counted again. [Packs](packs.md#room-for-the-whole-platform) says how it sizes the pool. Kubernetes' own pods come on top, and the pods that request nothing still use memory. That is why the [quickstart](../quickstart.md) asks for about 6 CPUs and 8 GiB free.

## The exit record

When a task's command ends, AX's runner writes one exit record to the task's log stream, and the task stays up: AX still reports it `Working` and ready, and Agent Substrate reports the actor running. The log is the only place to learn that the command ended.

The runner first logs `msg="started task command" pid=<pid> command="[…]"`. Then:

- exit 0 gives `level=INFO msg="task command completed successfully" pid=<pid>`, with no exit code;
- any other exit gives `level=ERROR msg="task command exited with error" pid=<pid> exitCode=<code> error="<text>"`;
- from AX's code, and not run: a command killed by a signal reports `exitCode=-1`, and a task with no command logs `no task command specified` and never writes an exit record.

The command's own output goes into the same stream, so an agent can print a line that looks like the record. Tenir's run driver accepts only a line in the runner's exact format whose `pid` equals the one in `started task command`, takes the first such line, and maps `completed successfully` to exit code 0. A run's result is therefore only as trustworthy as the agent that reports it. The [security model](../security-model.md) lists this.

The command and the runner write to one stream, and the runner logs `started task command` once the command runs, so an agent's first lines can come before it: on the suite's kind cluster they came 44 ms before. The lines an agent printed before that record, often its start-up error, are part of its output. An agent that ends without a newline has the exit record on the same line as its last words; Tenir reads the two apart.

The lines are also in the worker pod's own log, labelled with the actor (`ate.actor.name`, `ate.actor.uid`, `ate.atespace`). One worker's log mixes every actor that ran on it. Reading it needs `get` on `pods/log` in the worker namespace, which reaches every actor's output on that worker pool, whichever team it belongs to. Today every team's runs share one worker pool, so the run driver of one team could read another team's runs; the [security model](../security-model.md) lists this.

## What a run's log holds

Tenir takes as a run's output every line that the actor's own container wrote before the exit record, in order, without three kinds of lines that are not the agent's:

- the runner's records: a time, a level and one of the messages in the runner's code, in Go's text format. An agent that logs in the same format keeps its lines, unless a line carries one of those messages;
- gVisor's log lines (`I1123 16:09:47.343126  53 cli.go:282] …`), from the set-up before the runner's first record and from each gVisor command after it. An agent's own lines in that format stay;
- Agent Substrate's own records of the actor, which name no container.

A scenario's `output` check judges the whole output, before the secret filter. A run's log is the end of the output followed by the exit record, at most 20 lines and 4 KiB, through the secret filter. A line cut at the 4 KiB starts with `…`. `tenir runs --log <run>`, `tenir runs --json` and the console show the run's log, and the engine explains a failed run with it.

Tenir reads each line from the record that Agent Substrate's worker made of it. The worker puts a line of text in the record's `message`, so text comes back exactly as it was printed, spaces included. An array, a number and broken JSON are text to it. A line that is a JSON object becomes the record itself, with the worker's labels and a time added. Tenir takes those off again, but the record does not hold everything, so some lines come back changed:

| What the agent prints | What the log shows |
| --- | --- |
| An empty line | Nothing. The worker writes no record of it. |
| A JSON object | The same keys and values, with the keys sorted and no spaces around them. A key written twice keeps its last value. Numbers keep their digits. A character written as an escape can come back as itself, and `\u003c`, `\u003e` and `\u0026` always do. |
| `{"message":"text"}`, with no other key | `text`. The worker's record of the two is the same. |
| A JSON object with a `time` to the nanosecond, within a minute of when it was printed | The object without its `time`, which has the form of the one the worker adds. A `time` to the second or the millisecond stays. |
| A JSON object with keys that start with `ate.`, at its top or in its `labels` | The object without those keys. The worker keeps them for itself. |
| A JSON object with `labels` | Its labels, with each value as text. `labels` that are not an object are gone. Labels under `logging.googleapis.com/labels` come back under `labels`. |

A scenario that checks a line of JSON should therefore match one key and its value, such as `"starts":1`, and not the order of the keys or the spaces between them. Nothing in the log tells that an empty line was there.

## Usage records

The worker, not Agent Substrate's API server, writes one `Actor usage sampled` record per actor to its own log:

- an `initial` record right after resume;
- a `periodic` record on the worker's timer, every minute by default;
- a `final` record when the worker tears the activation down, which deleting the task does. It appeared within a second of the delete.

How to read them, which agrees with Agent Substrate's `docs/guides/observability.md`:

- **CPU seconds** are the highest `ate.stats.cpu.time` of the run's epoch. The counter restarts at zero with each `ate.actor.epoch`, so a run that was suspended and resumed sums the highest value of each epoch.
- **Peak memory** is the highest `ate.stats.memory.peak`. A program that held 64 MiB peaked at about 107 MB, so the sandbox and the runner add about 40 MB.
- **A short run** gets only an `initial` and a `final` record when it starts and ends within one tick of the timer. Tenir's run driver therefore deletes the task right after the exit record and waits for the `final` record before it writes the run's result.
- `kubectl ate logs actor` does not show these records. They are lines of the worker pod's log, with the actor's identity as top-level keys.

**On a kernel without memory pressure counters (PSI), a run killed for memory leaves no word of it.** Each worker says so at its start: `Kernel has no cgroup memory pressure (PSI), so sandboxes keep memory.max and an OOM kill in one can restart the worker`. The kernel then kills a run that reaches its limit, AX ends the task with `failed with 0: gVisor sandbox exited`, and the `final` record repeats the newest `periodic` one, since the sandbox's cgroup is gone. The timer cannot be made shorter than 50 seconds (`--usage-sample-interval`), and a `WorkerPool` takes no worker flags. On kind in Rancher Desktop, whose VM kernel has the counters off, a sandbox killed at 256 MiB was last sampled 12 to 53 seconds before the kill, at 147 to 248 MB, in eight runs of nine, and in the ninth 2.5 seconds before it, at the limit. So Tenir learns that a run was killed for memory only when a sample came in the seconds before the kill. With the counters, Agent Substrate's code gives a sandbox `memory.high` instead, kills one that stays over its limit itself, and ends the task with `killed for exceeding its memory limit`, which Tenir reads; that was not measured. `tenir preflight` cannot see which a node has, and reports `worker-pool/memory-pressure` as unknown.

## Private images on kind

Kubernetes does not pull an actor's image. `atelet`, Agent Substrate's node agent, pulls it into its own cache, and takes credentials only from kubelet image credential provider plugins, never from `imagePullSecrets`. Tenir installs the base manifests with those flags and mounts left out, so every pull is anonymous unless the charter names the nodes' provider (`imageCredentialProvider`). kind's nodes ship no plugin. A task whose image is private fails on resume with `UNAUTHORIZED: authentication required`.

So on kind, the registry the charter names for wrapped images, `registry.wraps`, must be one that a worker can read without signing in, such as the local kind registry. Elsewhere, it must be reachable over TLS (`atelet` allows plain HTTP only for loopback registries), and the nodes' credential provider must cover it when it needs credentials. A pull secret the charter names does not help here: it is for kubelet's pulls alone. Owners' images may stay private, because each task runs from its wrapped image, which Tenir pushes to `registry.wraps`.

On GKE, `atelet` runs the node's credential plugin inside its own pod. So it signs in to Artifact Registry as its own Kubernetes service account, `ate-system/atelet`, through Workload Identity, and not as the node. The setup that Tenir tested on GKE lets both read the registry, and the tasks' images were pulled there.

## The installer's settings

Agent Substrate v1.0.1 publishes no installer binary or image, so Tenir builds one around `ate-setup` and runs it as a Kubernetes Job. It reads its settings from a `SubstrateInstall` document mounted from a ConfigMap. The installer refuses a document that breaks its rules:

- a setting that holds a list is one comma-separated string; a YAML list is refused;
- a setting that holds JSON is a quoted string; a nested map is read as more keys;
- an unknown key is refused.

Tenir never sets the installer's `kindCluster` profile, so its kind checks, `docker info` and a `kind-<name>` context, never run, and every cluster is installed alike, through the pod's own service account. The image still carries a `docker` stand-in that answers `info` and refuses anything else.

Run again over a working install, the installer converges in about half a minute without making new key material. The installer creates CRDs, cluster roles and their bindings, namespaces and trust bundles, which is why its service account is cluster-admin. Its default bootstrap owners include `ate-system:ate-client`, which the installer itself warns makes anyone who can mint that account's token a global owner; Tenir names the bootstrap owners itself and leaves that account out.

Agent Substrate's API server accepts a pod's service account token, as the access Job and the session drivers send it, only when the token's `iss` is exactly the issuer the installer found when it first wrote its authentication settings: the installer's `EXPECTED_JWT_ISSUER` when set, else one built from the project, location and cluster name when all three are set, else the issuer the cluster's discovery document names, else `https://kubernetes.default.svc`. A later run, an install over it or an upgrade, keeps settings that are valid, unless `EXPECTED_JWT_ISSUER` is set, which Tenir does not set (`ensureAPIAuthenticationConfig` in `cmd/ate-setup/internal/steps/prereqs.go`). So after a cluster's issuer changes, Agent Substrate's API server goes on refusing tokens of the new issuer until its settings are written again. It verifies the token with keys it fetches itself, by OpenID discovery, from `<issuer>/.well-known/openid-configuration` and the `jwks_uri` there (`jwtIssuer` and `kubernetesJWTProvider` in `cmd/ate-setup/internal/steps/create.go`, and `internal/oidcjwt`, at v1.0.1). For `https://kubernetes.default.svc` and `https://kubernetes.default.svc.cluster.local` it uses the pod's own CA and token to reach the cluster's API server; any other issuer must be an `https` address its pods can reach that serves the discovery document, as a managed cluster's public issuer does. An issuer that no pod reaches fails Agent Substrate's own install: its API server answers every pod's token `Unauthenticated`, `invalid bearer token`.

## Snapshot storage

The installer's storage settings (`storage.bucketName`, `storage.snapshotLocation` and GCS's `storage.transferGSAName`) name the bucket and the location, but not the backend. The backend is chosen by environment variables of the object-store plugin, a sidecar beside `atelet` and beside `ate-api-server`; `ATE_STORAGE_BACKEND=s3` selects S3, read through the standard `AWS_*` variables, and anything else selects GCS with ambient credentials. Upstream's base manifests set `ATE_STORAGE_BACKEND: gcs` as a literal on both sidecars, no setting reaches them, and the installer applies its manifests with forced server-side apply, so a patch applied afterwards does not last.

Tenir's installer image therefore carries its own patch of the base manifests (`packs/agent-substrate/installer/base.patch`). Both sidecars read the ConfigMap `ate-snapshot-store`, which is optional, in place of the literal, and the Secret that the charter names, which the installer's entrypoint (`tenir-manifests`) adds below a marker the patch leaves. Without either, the backend is unset, which is GCS, as before.

Tenir passes the charter's `snapshotStorage` on unchanged and keeps no list of stores. Its `settings` go into the installer's settings under their own names, such as `storage.snapshotLocation`; its `plugin` variables go into the ConfigMap; its `secret` goes to both sidecars, which do not start without it. Ops make that Secret: Tenir writes none and reads none. `tenir-manifests` applies the ConfigMap with atelet, since `ate-system` exists only once the installer runs, and its digest on both pod templates rolls them when it changes. With settings and no plugin variables the ConfigMap is empty, so the plugin's default backend serves and no variable of an earlier store stays. A charter of Tenir 0.8.0 or 0.8.1 names a bucket instead (`endpoint`, `bucket`, `region`). The pack renders it as they did: `storage.bucketName`, `storage.snapshotLocation: s3://<bucket>/`, and the variables `ATE_STORAGE_BACKEND=s3`, `AWS_ENDPOINT_URL`, `AWS_REGION` and `AWS_S3_USE_PATH_STYLE=true`, with the Secret `ate-snapshot-store-keys` when it is there.

Every cluster, kind's among them, gets the same base manifests: Tenir never sets the installer's `kindCluster` profile, which would bring RustFS and kind's own manifests. Which stores the plugin speaks, and how each authenticates, is upstream's to say: see [Snapshot storage](https://github.com/agent-substrate/substrate/blob/v1.0.1/docs/guides/operator-install.md#snapshot-storage) in its operator guide. A key in the Secret is read by the sidecar on every node, so every node holds it. On GKE, Agent Substrate wrote its snapshots to RustFS, an S3-compatible store that the test ran in the cluster over plain HTTP, and deleted them when the tasks ended (seen on 2026-12-03). No bucket over TLS has been tried, and no store through the charter's new settings. The installer asks for a GCS transfer service account on every install but kind's, so the same patch lets an install whose snapshot location is `s3://` go without one. When `gcp.projectID` is set and no context is, the installer fetches GKE credentials with `gcloud`, which the installer's pod does not have: the same patch makes it use the pod's own account when it runs in a pod.

The same patch drops atelet's image credential provider flags, mounts and host paths, which are GKE's (`/home/kubernetes/bin`, `/etc/srv/kubernetes/cri_auth_config.yaml`) and, created empty on another node, keep atelet from starting. They come back, with the node's own paths, when the pack's `imageCredentialProviderConfig` and `imageCredentialProviderBinDir` name them; without them atelet pulls images anonymously. The patch also leaves the router's `PodMonitoring` (`atenet-router-monitoring.yaml`) out of the base: it is a kind of GKE's managed Prometheus, which no other cluster defines, and its apply failed the whole install on kind (seen on GitHub's runner on 2026-12-05). On GKE, the router is no longer scraped by managed Prometheus.

Upstream's bundled PostgreSQL claims a 500 GiB volume, for headroom: a full write-ahead log stops the database, and on Persistent Disk a larger disk is also faster. A region's disk quota may not allow it: the region of the GKE test allowed 250 GB of SSD. The same patch leaves a marker above the size in the StatefulSet's volume claim, and `tenir-manifests` writes the pack's `databaseVolumeSize` there when it is another size. The StorageClass goes through the installer's own setting, `ateapi.postgres.storageClass`, which sets the claim's `storageClassName`. Both apply when the installer first makes the volume: Kubernetes refuses a change to a StatefulSet's volume claim, and upstream's setting says to delete the StatefulSet and its claim first.

The image build applies the patch with no fuzz and renders the base and kind overlays and the database's manifest, with and without these settings, in a test (`tenir_render_test.go`), so an image whose manifests render otherwise is never pushed.

## Commands inside a task

Tenir's scenario checks run a command inside a task the way `ax ssh` does: through Agent Substrate's router, `atenet-router` in `ate-system`, with the metadata `ate-target-actor: <atespace>/<actor>`, calling the guest services `ProcessService` and `FileSystemService` from `github.com/agent-substrate/env`. A pod needs:

1. its identity among the router's allowed identities (the installer setting `ingressAllowedSPIFFEIDs`);
2. a certificate for its own service account, from a projected `podCertificate` volume with the signer `podidentity.podcert.ate.dev/identity`;
3. the router's certificate authority, from a projected `clusterTrustBundle` with the signer `servicedns.podcert.ate.dev/identity`;
4. a task with `debug: true`; without it the task serves no process service.

Agent Substrate issues the certificate and the trust bundle, and a pod that mounts them does not start before it runs. The keeper installs Agent Substrate, so the keeper that `tenir install` deploys mounts neither. The keeper's Deployment in the record mounts both once Agent Substrate's install is done, and the keeper restarts with them when Argo CD applies it. Until then it reaches no router.

It needs no Kubernetes role. A pod whose identity is not allowed is refused at the TLS handshake. Every allowed identity can run commands in every task that has `debug: true`, so Tenir sets `debug: true` only on the tasks it checks, and keeps the list to AX and the keeper.
