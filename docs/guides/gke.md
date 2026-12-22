# Tenir on Google Kubernetes Engine

This guide takes you from a Google Cloud project to a task that Tenir keeps on Google Kubernetes Engine (GKE), and then through an upgrade. It is for ops who want to try Tenir on GKE.

What is here was tested, except where a section says it was not; the list at the end gathers what was not. Onboarding was run with the released `tenir` 0.8.2, on 2026-12-10, on a cluster of two nodes. The upgrade was run with test builds of Tenir, on 2026-12-04, on a cluster of one node. The commands and outputs are the ones from those runs, with names replaced by placeholders such as `<project>`. The agent's run was made on 2026-12-19, with a build of `main`, on a cluster of one node, and made again the same day with the release's candidate build, `tenir 0.9.0`, on a new cluster.

## What was tested

| What | In the test |
| --- | --- |
| The cluster | One Standard GKE cluster in one zone, amd64. Onboarding: two `e2-standard-4` nodes (4 vCPUs and 16 GB each), Kubernetes 1.37.3. The upgrade: one `e2-standard-8` node (8 vCPUs, 32 GB), Kubernetes 1.37.2 |
| The registry | One Artifact Registry repository, with one key that pushes and one that only reads. Onboarding named it as the registry and as the mirror |
| The bucket for snapshots | Onboarding: a Cloud Storage bucket, through its S3 interface, which refused Agent Substrate's uploads ([#184](https://github.com/tenir-dev/tenir/issues/184)). The upgrade: RustFS, an S3-compatible store, run in the cluster over plain HTTP |
| Onboarding | `tenir onboard` 0.8.2, from the cluster with nothing of Tenir's on it to the sample task kept, with the registry's Secrets made with `kubectl` and the images copied with `tenir copy-images` |
| An upgrade | Agent Substrate from v1.0.0 to v1.0.1, with Tenir moving itself first, in 40 minutes |
| An agent | The onboarding test with its agent part, on one node of 12 CPUs and 32 GB, Kubernetes 1.37.3, Artifact Registry as the registry, Agent Substrate v1.0.1, RustFS 1.0.7 in the cluster as the store, a build of `main` at `5fa04b2`: from the empty cluster to an agent kept and called, in 1 hour 17 minutes. Then the same with the release's candidate build, `tenir 0.9.0`, on a new cluster: all twelve agent steps passed. [Agents on GKE](#agents-on-gke) says what they showed |

## 1. Make the cluster and the registry

The tested setup was made with [OpenTofu](https://opentofu.org/). `gcloud` can make the same resources, but the steps on this page were tested with OpenTofu only.

### What the cluster needs, and why

| Setting | Why |
| --- | --- |
| A Standard cluster, at Kubernetes 1.36 or 1.37 | Tenir's preflight checks this range for Agent Substrate. The test used `1.37.3-gke.1094000` on the Rapid channel, the only channel that offered 1.37 in December 2026; GKE no longer accepted the `1.37.2-gke.1325000` of an earlier run. GKE retires versions: if it refuses this one, take a newer 1.37. |
| The beta APIs `certificates.k8s.io/v1beta1/clustertrustbundles` and `podcertificaterequests` | Agent Substrate issues its pods' certificates through them. |
| Dataplane V2 (`ADVANCED_DATAPATH`) | It enforces network policies. A network policy is the only guard of AX's server. |
| Workload Identity | Agent Substrate's node agent, `atelet`, signs in to the registry as its own Kubernetes service account. |
| About 8 vCPUs, on one node or more | The platform needs about 6 CPUs and 8 GiB free on all the nodes together, and one node with room for Agent Substrate's database, which asks 2010m CPU alone. The tests used one `e2-standard-8`, and two `e2-standard-4`. See [On two nodes](#on-two-nodes). |
| `COS_CONTAINERD` nodes | The tested node image. Its kernel, 6.18, is new enough for Agent Substrate, which needs 6.7 or newer. |
| `fs.inotify.max_user_instances` at 65536 and `fs.inotify.max_user_watches` at 1048576 | More than the node image's defaults, for the sandboxes. |

The registry needs one key that pushes and one that only reads. Two more principals must read it: the nodes' service account, and `atelet`'s Workload Identity principal. `atelet` runs the node's credential plugin inside its own pod, so it signs in as itself and not as the node.

To make service account keys, your project must allow them. Some organizations block them with the policy `iam.disableServiceAccountKeyCreation`.

### The OpenTofu file

This is the tested file, cut down to what Tenir needs. It is Tenir's own, under the same licence. Save it as `main.tf` in an empty folder.

```hcl
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0

terraform {
  required_version = ">= 1.8.0"
  required_providers {
    google = {
      source  = "hashicorp/google"
      version = "8.12.0"
    }
  }
}

variable "project" { type = string } # the project's id
variable "region" { type = string }  # such as us-central1
variable "zone" { type = string }    # in the region, such as us-central1-a
variable "name" {
  type    = string
  default = "tenir"
}

provider "google" {
  project = var.project
  region  = var.region
  zone    = var.zone

  # Your own sign-in has no project of its own: count its calls on this one.
  user_project_override = true
  billing_project       = var.project
}

locals {
  # Agent Substrate's atelet runs the node's image credential plugin inside
  # its own pod, so it signs in as this principal and not as the node.
  atelet = "principal://iam.googleapis.com/projects/${data.google_project.this.number}/locations/global/workloadIdentityPools/${var.project}.svc.id.goog/subject/ns/ate-system/sa/atelet"
}

resource "google_project_service" "api" {
  for_each = toset([
    "artifactregistry.googleapis.com",
    "cloudresourcemanager.googleapis.com",
    "compute.googleapis.com",
    "container.googleapis.com",
    "iam.googleapis.com",
  ])

  service            = each.key
  disable_on_destroy = false
}

data "google_project" "this" {
  depends_on = [google_project_service.api]
}

# The network.

resource "google_compute_network" "this" {
  name                    = var.name
  auto_create_subnetworks = false

  depends_on = [google_project_service.api]
}

resource "google_compute_subnetwork" "this" {
  name                     = var.name
  network                  = google_compute_network.this.id
  ip_cidr_range            = "10.10.0.0/20"
  private_ip_google_access = true
}

# The cluster.

resource "google_service_account" "node" {
  account_id   = "${var.name}-node"
  display_name = "Nodes of ${var.name}"

  depends_on = [google_project_service.api]
}

resource "google_project_iam_member" "node" {
  project = var.project
  role    = "roles/container.defaultNodeServiceAccount"
  member  = google_service_account.node.member
}

resource "google_container_cluster" "this" {
  name     = var.name
  location = var.zone

  network    = google_compute_network.this.id
  subnetwork = google_compute_subnetwork.this.id
  ip_allocation_policy {}

  release_channel {
    channel = "RAPID"
  }
  min_master_version = "1.37.3-gke.1094000"

  # Agent Substrate issues its pods' certificates through these.
  enable_k8s_beta_apis {
    enabled_apis = [
      "certificates.k8s.io/v1beta1/clustertrustbundles",
      "certificates.k8s.io/v1beta1/podcertificaterequests",
    ]
  }

  # AX's server is guarded by a network policy alone: Dataplane V2 enforces it.
  datapath_provider = "ADVANCED_DATAPATH"

  workload_identity_config {
    workload_pool = "${var.project}.svc.id.goog"
  }

  # The test turned these off to leave the node's room to the platform.
  logging_service    = "none"
  monitoring_service = "none"

  # The onboarding test of 0.8.2 used 2 nodes of e2-standard-4.
  initial_node_count = 1
  node_config {
    machine_type    = "e2-standard-8"
    image_type      = "COS_CONTAINERD"
    disk_type       = "pd-balanced"
    disk_size_gb    = 100
    service_account = google_service_account.node.email
    oauth_scopes    = ["https://www.googleapis.com/auth/cloud-platform"]

    workload_metadata_config {
      mode = "GKE_METADATA"
    }

    linux_node_config {
      # More than Container-Optimized OS's 128 and 8192, for the sandboxes.
      sysctls = {
        "fs.inotify.max_user_instances" = "65536"
        "fs.inotify.max_user_watches"   = "1048576"
      }
    }
  }

  deletion_protection = false

  depends_on = [google_project_iam_member.node]
}

# The registry, and who may read it and push to it.

resource "google_artifact_registry_repository" "this" {
  repository_id = var.name
  location      = var.region
  format        = "DOCKER"

  depends_on = [google_project_service.api]
}

resource "google_service_account" "registry" {
  for_each = { push = "Pushes to", read = "Reads" }

  account_id   = "${var.name}-${each.key}"
  display_name = "${each.value} the registry ${var.name}"

  depends_on = [google_project_service.api]
}

resource "google_service_account_key" "registry" {
  for_each = google_service_account.registry

  service_account_id = each.value.name
}

resource "google_artifact_registry_repository_iam_member" "this" {
  for_each = {
    push   = { role = "roles/artifactregistry.writer", member = google_service_account.registry["push"].member }
    read   = { role = "roles/artifactregistry.reader", member = google_service_account.registry["read"].member }
    node   = { role = "roles/artifactregistry.reader", member = google_service_account.node.member }
    atelet = { role = "roles/artifactregistry.reader", member = local.atelet }
  }

  location   = google_artifact_registry_repository.this.location
  repository = google_artifact_registry_repository.this.name
  role       = each.value.role
  member     = each.value.member

  # The project's workload identity pool comes with its first cluster.
  depends_on = [google_container_cluster.this]
}

# What the next steps read.

output "cluster" {
  value = {
    endpoint = "https://${google_container_cluster.this.endpoint}"
    ca       = google_container_cluster.this.master_auth[0].cluster_ca_certificate
    context  = "gke_${var.project}_${var.zone}_${google_container_cluster.this.name}"
  }
}

output "registry" {
  value = "${var.region}-docker.pkg.dev/${var.project}/${google_artifact_registry_repository.this.repository_id}"
}

# Docker configurations: the user is _json_key, the password the key's JSON.
output "docker_config" {
  sensitive = true
  value = {
    for who, key in google_service_account_key.registry : who => jsonencode({
      auths = {
        "${var.region}-docker.pkg.dev" = {
          auth = base64encode("_json_key:${jsonencode(jsondecode(base64decode(key.private_key)))}")
        }
      }
    })
  }
}
```

OpenTofu keeps the keys in its state file, so keep that folder private.

Sign in to Google once. It opens a browser, and saves a file under `~/.config/gcloud` that OpenTofu and the cluster's sign-in plugin read:

```bash
gcloud auth application-default login
gcloud components install gke-gcloud-auth-plugin
```

Then make it all:

```bash
tofu init
tofu apply -var project=<project> -var region=<region> -var zone=<zone>
```

### A database disk the quota allows

Agent Substrate's database claims a 500 GiB volume from the cluster's default StorageClass, and AX's claims 10 GiB. If the region's disk quota does not allow 500 GiB of that kind of disk, the volume is refused and the platform is not built. Tenir cannot read the quota, so check it before you onboard. On GKE, the default class, `standard-rwo`, makes SSD disks.

You can choose the database's volume when you onboard, with two flags of `tenir onboard`, `tenir init` and `tenir preflight`:

- `--database-volume-size 100Gi` claims a smaller volume. Upstream chose 500 GiB for headroom: a full write-ahead log stops the database. On Persistent Disk, a smaller disk is also slower.
- `--database-storage-class <class>` makes it from another StorageClass, such as one of `pd-standard` disks. `pd-standard` disks are slower and are not counted against the SSD quota.

The charter keeps them in `databaseVolume: { size, storageClass }`. Agent Substrate's installer makes the volume once, on the platform's first build, so choose before then: an installed platform keeps its volume as it was made. `tenir preflight` says the size you give, and checks that the cluster has the class you name.

The onboarding test of 0.8.2 used these flags. Its region's SSD quota was 250 GB, which two nodes' 100 GB disks nearly filled, so it made a StorageClass of `pd-standard` disks and named it with `--database-storage-class`: the database's volume was made from it, at 500Gi, and AX's from the default class. The upgrade's test ran before these flags. Its region's SSD quota was 250 GB too, so it made a StorageClass of `pd-standard` disks the default for the whole cluster, and took the default mark off GKE's own `standard-rwo`. This still works, and it changes the disks of AX's database too. To use SSD disks of 500 GiB instead, ask Google for a higher quota.

```bash
kubectl apply -f - <<'YAML'
apiVersion: storage.k8s.io/v1
kind: StorageClass
metadata:
  name: tenir-default
  annotations:
    storageclass.kubernetes.io/is-default-class: "true"
provisioner: pd.csi.storage.gke.io
parameters:
  type: pd-standard
volumeBindingMode: WaitForFirstConsumer
allowVolumeExpansion: true
reclaimPolicy: Delete
YAML
kubectl annotate --overwrite storageclass standard-rwo storageclass.kubernetes.io/is-default-class=false
```

Run these with `kubectl`, once you have the kubeconfig of step 3 (`export KUBECONFIG=$PWD/kubeconfig`). `tenir preflight` then names the class and the size:

```text
unknown  agent-substrate/default-storage-class: a volume of 500Gi will be asked for, from tenir-default (provisioner pd.csi.storage.gke.io), the default StorageClass, and Tenir cannot know whether the quota on the cluster's disks allows it. If it does not, the volume is refused and the platform is not built: ask for less with --database-volume-size, for a cheaper kind with --database-storage-class, or have the quota raised.
```

With `--database-volume-size 100Gi --database-storage-class standard-rwo` instead, it says:

```text
unknown  agent-substrate/default-storage-class: a volume of 100Gi will be asked for, from the StorageClass standard-rwo (provisioner pd.csi.storage.gke.io), and Tenir cannot know whether the quota on the cluster's disks allows it. If it does not, the volume is refused and the platform is not built: ask for less with --database-volume-size, for a cheaper kind with --database-storage-class, or have the quota raised.
```

## 2. Choose a bucket for snapshots

Agent Substrate saves sandbox snapshots in a bucket, through its object-store plugin; [its operator guide](https://github.com/agent-substrate/substrate/blob/v1.0.1/docs/guides/operator-install.md#snapshot-storage) says which stores it speaks. Tenir passes Agent Substrate's own settings on, under their own names, and the credential stays yours: an identity that Agent Substrate's pods run as, or a Secret you make in `ate-system`. Two ways to do it on GKE follow, as examples. The onboarding test of 0.8.2 ran the second through the new settings, with a Cloud Storage bucket through its S3 interface, and Cloud Storage refused the uploads ([#184](https://github.com/tenir-dev/tenir/issues/184)). The upgrade's test ran a store in the cluster over plain HTTP, in the form of 0.8.0 and 0.8.1. The first way has not run yet.

### Snapshots on GCS

On GCS, Agent Substrate runs each snapshot transfer on a token scoped to one actor, so no node holds a key to the bucket. Its API server's credential exchange makes that token as a transfer service account, which you make, with the rights upstream's [operator guide](https://github.com/agent-substrate/substrate/blob/v1.0.1/docs/guides/operator-install.md#snapshot-storage) names: object admin and bucket viewer on the bucket. The API server's own account, `ate-api-server` in `ate-system`, needs the right to make tokens as it. The cluster above has Workload Identity, so that account is a principal of its own:

```bash
gcloud storage buckets create gs://<bucket> --project <project> --location <region>
gcloud iam service-accounts create ate-snapshot-transfer --project <project>
for role in roles/storage.objectAdmin roles/storage.bucketViewer; do
  gcloud storage buckets add-iam-policy-binding gs://<bucket> --role "$role" \
    --member serviceAccount:ate-snapshot-transfer@<project>.iam.gserviceaccount.com
done
gcloud iam service-accounts add-iam-policy-binding ate-snapshot-transfer@<project>.iam.gserviceaccount.com \
  --project <project> --role roles/iam.serviceAccountTokenCreator \
  --member principal://iam.googleapis.com/projects/<project number>/locations/global/workloadIdentityPools/<project>.svc.id.goog/subject/ns/ate-system/sa/ate-api-server
```

substrate-gke's `tools/setup-gcp create bucket` and `create iam` make the same for you. Then give Agent Substrate's four settings, and no plugin variable and no Secret: without them the plugin's backend is GCS, with the pods' own identity.

```text
--snapshot-setting storage.snapshotLocation=gs://<bucket>/
--snapshot-setting storage.bucketName=<bucket>
--snapshot-setting storage.transferGSAName=ate-snapshot-transfer
--snapshot-setting gcp.projectID=<project>
```

This way has not been tried with Tenir yet.

### Snapshots in an S3 bucket

Any bucket that speaks S3 and that the cluster reaches, except, for now, Cloud Storage's S3 interface. The onboarding test of 0.8.2 gave a Cloud Storage bucket and its HMAC keys, with `AWS_ENDPOINT_URL=https://storage.googleapis.com`. Preflight was met, but the plugin's upload of the first snapshot got `403` from Cloud Storage, and Agent Substrate marked the snapshot's sandbox as crashed; the bucket stayed empty. The same keys put and deleted an object with the AWS CLI from a pod, so the keys and their rights were sound: the fault is in how the plugin signs its requests ([#184](https://github.com/tenir-dev/tenir/issues/184), upstream [agent-substrate/substrate#4086](https://github.com/agent-substrate/substrate/issues/4086)). The task was still kept: its runs do not need a snapshot. For a bucket on Google Cloud, use [Snapshots on GCS](#snapshots-on-gcs) instead.

The upgrade's test ran its own store in the cluster: RustFS 1.0.7 in its own namespace, over plain HTTP, at `http://<service>.<namespace>.svc.cluster.local:9000`. Agent Substrate wrote its snapshots there and deleted them when the tasks ended. The test's store had no volume, so it kept nothing across a restart. That is fine for a test, and not for keeping snapshots.

S3 has no token for each actor: the plugin on every node reads the same key, so give it a key to this bucket alone. Write it to a file of two plain `NAME=value` lines, with no quotes and no `export`, readable by you alone, and make a Secret of it in `ate-system`:

```text
AWS_ACCESS_KEY_ID=<key id>
AWS_SECRET_ACCESS_KEY=<secret key>
```

```bash
kubectl --kubeconfig kubeconfig --context gke_<project>_<zone>_<cluster> create namespace ate-system
kubectl --kubeconfig kubeconfig --context gke_<project>_<zone>_<cluster> \
  -n ate-system create secret generic snapshot-keys --from-env-file=snapshot-keys.env
```

Agent Substrate's installer keeps a namespace you made first. Then give its settings, its plugin's variables and the Secret:

```text
--snapshot-setting storage.snapshotLocation=s3://<bucket>/
--snapshot-setting storage.bucketName=<bucket>
--snapshot-plugin-env ATE_STORAGE_BACKEND=s3
--snapshot-plugin-env AWS_ENDPOINT_URL=<url>
--snapshot-plugin-env AWS_REGION=<region>
--snapshot-plugin-env AWS_S3_USE_PATH_STYLE=true
--snapshot-secret snapshot-keys
```

`tenir preflight` checks that the settings say where snapshots go, and that the Secret is in `ate-system`, from its metadata alone. It asks the bucket nothing: the first snapshot that Agent Substrate writes shows that the store works.

## 3. Write the files Tenir reads

Tenir reads no registry credential: you put the registry's credentials in Secrets on the cluster, and `tenir copy-images`, which you run, reads the push file. Both read the files as they are, so a Docker configuration that leaves a registry to `credsStore` or `credHelpers` does not serve.

**The registry's two files.** Each is a Docker configuration whose `auths` hold an Artifact Registry key as the user `_json_key`:

```json
{"auths": {"<region>-docker.pkg.dev": {"auth": "<base64 of _json_key:<the key's JSON>>"}}}
```

The OpenTofu file above makes both:

```bash
tofu output -json docker_config | jq -er .push > registry-push.json
tofu output -json docker_config | jq -er .read > registry-read.json
chmod 600 registry-push.json registry-read.json
```

**The kubeconfig and its context.** The test wrote a kubeconfig whose user runs `gke-gcloud-auth-plugin` with your Google sign-in from step 1, both named by their full paths:

```bash
cluster=$(tofu output -json cluster)
jq -n --argjson c "$cluster" \
  --arg plugin "$(command -v gke-gcloud-auth-plugin)" \
  --arg adc "$HOME/.config/gcloud/application_default_credentials.json" '{
  apiVersion: "v1", kind: "Config", "current-context": $c.context,
  clusters: [{name: $c.context, cluster: {server: $c.endpoint, "certificate-authority-data": $c.ca}}],
  contexts: [{name: $c.context, context: {cluster: $c.context, user: $c.context}}],
  users: [{name: $c.context, user: {exec: {
    apiVersion: "client.authentication.k8s.io/v1beta1", command: $plugin,
    args: ["--use_application_default_credentials"],
    env: [{name: "GOOGLE_APPLICATION_CREDENTIALS", value: $adc}],
    interactiveMode: "Never", provideClusterInfo: true}}}]}' > kubeconfig
chmod 600 kubeconfig
```

Its context is `gke_<project>_<zone>_<cluster>`. `gcloud container clusters get-credentials` also writes a kubeconfig, but the test did not use it.

## 4. Onboard

You also need what the [quickstart](../quickstart.md#what-you-need) lists for every cluster: `tenir`, a signed-in `gh`, and a GitHub account or organisation.

Tenir reads no registry credential: you make the registry's Secrets and copy the images yourself, and onboarding names them. The commands below are the ones the tested run used, with `tenir` 0.8.2, except that its `<url>` was Cloud Storage's, `https://storage.googleapis.com`, without `AWS_S3_USE_PATH_STYLE`, and it added `--database-storage-class`. First, the two Secrets in `tenir-system`, and the release's images in the Artifact Registry repository, which the nodes pull from with their own sign-in. Copy the images before you onboard: onboarding cannot check a repository that asks for a sign-in, as the list below says.

```bash
k="kubectl --kubeconfig kubeconfig --context gke_<project>_<zone>_<cluster>"
$k create namespace tenir-system
$k -n tenir-system create secret generic tenir-registry-push \
  --type=kubernetes.io/dockerconfigjson --from-file=.dockerconfigjson=registry-push.json
$k -n tenir-system create secret generic tenir-registry-read \
  --type=kubernetes.io/dockerconfigjson --from-file=.dockerconfigjson=registry-read.json
tenir copy-images --to <region>-docker.pkg.dev/<project>/<repository> --registry-config registry-push.json
```

Then:

```bash
tenir onboard \
  --kubeconfig kubeconfig --context gke_<project>_<zone>_<cluster> \
  --registry <region>-docker.pkg.dev/<project>/<repository> \
  --mirror <region>-docker.pkg.dev/<project>/<repository> --read-secret tenir-registry-read \
  --snapshot-setting storage.snapshotLocation=s3://<bucket>/ --snapshot-setting storage.bucketName=<bucket> \
  --snapshot-plugin-env ATE_STORAGE_BACKEND=s3 --snapshot-plugin-env AWS_ENDPOINT_URL=<url> \
  --snapshot-plugin-env AWS_REGION=<region> --snapshot-plugin-env AWS_S3_USE_PATH_STYLE=true \
  --snapshot-secret snapshot-keys \
  --image-credential-provider-config /etc/srv/kubernetes/cri_auth_config.yaml \
  --image-credential-provider-bin-dir /home/kubernetes/bin
```

- The `--snapshot-*` flags are the S3 bucket's from step 2. For a GCS bucket, give its four `--snapshot-setting` flags in their place.
- The two `--image-credential-provider-*` paths are where a GKE node keeps its image sign-in settings and the program that signs in. Without them, `atelet` pulls the tasks' images without signing in, which a private repository refuses.
- To give Agent Substrate's database a smaller disk, or one of another StorageClass, add `--database-volume-size` or `--database-storage-class`, as [a database disk the quota allows](#a-database-disk-the-quota-allows) says. The test added `--database-storage-class` with a class of `pd-standard` disks.
- `--mirror` has the cluster pull every pack image from the Artifact Registry repository, where `tenir copy-images` put them. Onboarding copies nothing. In the test, 0.8.2 read the mirror as anyone, so it could not check the private repository: before the copy, the step `images` found that none of the 21 images could be read from this machine, ended done without waiting, and pinned Tenir's own image by its tag ([#268](https://github.com/tenir-dev/tenir/issues/268)). The step now reads such a mirror on the cluster, with the Secret of `--read-secret`, waits until it holds every image, and pins Tenir's own image by its digest. In the test, `tenir copy-images` copied the 21 images, 4.4 GB, in 10 minutes, Tenir's own last. On a machine that cannot reach where Tenir's images are published, add `--from-layouts <folder>` to `tenir copy-images`, a folder that holds the images as files, as [Releasing](../contributing/releasing.md#tenirs-images-as-files) says. The tested runs read them from such a folder.
- The repository asks for a sign-in, so the step `gate` waits until you set the record's secret `TENIR_REGISTRY_AUTH` from `registry-read.json`, with the `gh secret set` command it prints. It holds read rights alone. The gate still pulls Tenir's own image from `ghcr.io/tenir-dev/tenir`, never from the mirror: the test's workflow log shows `docker pull` of `ghcr.io/tenir-dev/tenir:0.8.2`.
- When a Secret it names is missing, the step `preflight` waits, and prints the `kubectl` commands that make it. In the test, with `tenir-registry-read` not made yet, it said, cut down:

  ```text
  It waits on you: The Secret tenir-registry-read for the registry <registry> is not in tenir-system yet. Tenir writes no registry credential: make it there, of type kubernetes.io/dockerconfigjson, ...
  kubectl --kubeconfig kubeconfig --context <context> -n tenir-system create secret generic tenir-registry-read --type=kubernetes.io/dockerconfigjson --from-file=.dockerconfigjson=<your Docker configuration>.
  ```

- The step `install` writes no registry Secret: in the test, `tenir-system` held `tenir-registry-push` and `tenir-registry-read` before it, and only `tenir-github-app` more after it. The step `sample` made `echo` with a Job in `tenir-system`, which pushed it with `tenir-registry-push` in 16 seconds; no registry credential reached the machine, and the state keeps the Secrets by their names alone.
- [The reference](../reference/cli.md#tenir-onboard) has every flag.

### What you see and approve

`tenir onboard` asks before its first change on each side: before it installs Tenir on the cluster, and before it creates the record repository on GitHub. On GitHub, you click four pages to make Tenir's two apps, as the [quickstart](../quickstart.md#what-you-will-click) says. Later it asks you twice, as ops: to approve the platform's first build, and to approve the sample task's placement. In the test, `--yes` and `--approve build,placement` gave these answers beforehand.

These are lines from the tested run, cut down. It stopped three times before them, each time on purpose: for the read Secret, for the four clicks, and for `TENIR_REGISTRY_AUTH`.

```text
12:59:25    5. done   Read the cluster gke through its context, and judge what it offers against what this release's packs need, with the registry <registry> and the Secrets you made for it.
13:23:42   11. done   Pin Tenir's own image by its digest, and when you name a mirror, check that it holds every image this release's packs pin.
13:35:38   12. done   Set up the gate on <owner>/<record>: ...
13:36:19   13. done   Install Tenir on the cluster gke, as you, through the context <context>: Argo CD, the keeper and its Secrets. Then wait for the keeper.
13:36:26        the Job tenir-sample-6c5mc in tenir-system makes it with Tenir's image and pushes it with the Secret tenir-registry-push
13:38:04   15. done   Make the sample agent echo on the cluster, with a Job that pushes it to the registry with your push Secret, declare it as team growth's workload, and accept it.
13:38:40        #3 "Build the platform on gke: 9 steps of 5 components" is open, and the gate judges it
13:38:59        Approved #3 "Build the platform on gke: 9 steps of 5 components" in your name, as ops.
13:44:10   16. done   Approve the platform's first build on gke in your name, as ops, when its pull request is there; then wait until the build is done.
13:45:05        #5 "Place growth/echo on gke" is open, and the gate judges it
13:45:25        Approved #5 "Place growth/echo on gke" in your name, as ops.
13:46:40   17. done   Approve the placement of growth/echo on gke in your name, as ops, when its pull request is there; then wait until it is merged.
13:48:29   18. done   Wait until growth/echo is kept: its scenario proven.
13:48:29 Every step is done.
```

Without `--approve`, it asks `Approve #3 "…" in your name, as ops?` at that point, and goes on once you answer yes.

### How long it takes

In the test, the run after the images were copied took 13 minutes 27 seconds to the task kept: the gate's check 26 seconds, the install 38 seconds, the build's pull request open 3 minutes 38 seconds after the start, the build 5 minutes 11 seconds from its approval, and the task kept 3 minutes 4 seconds after its placement was approved. Before that run, the copy of the images took 10 minutes, and the person's own steps took what they took: the Secrets, the four clicks and the secret `TENIR_REGISTRY_AUTH`.

Right after the step `kept`, `tenir status` still said `unmet  its scenarios have not run at <commit> yet`, for one tick of the keeper; from the next ticks on, it said `kept`.

### What preflight said

`tenir preflight` reported `10 met, 0 not met, 2 unknown` on both tested clusters. The two it cannot know from the Kubernetes API are the feature gate `ClusterTrustBundleProjection` and the kernel's memory pressure counters (PSI). The runs passed with both unknown; on the two nodes, a pod on each found `/proc/pressure/memory`. Releases after 0.9.0 also report the two databases' volumes as unknown, since the API does not show the disk quota. The room was met:

```text
met      platform/room: 6607m CPU and 24.9 GiB are free, the platform needs 3200m CPU and 3.2 GiB: 2310m CPU and 1.8 GiB for agent-substrate, 200m CPU and 384 MiB for ax, 190m CPU and 576 MiB for tenir, and 500m CPU and 512 MiB for the worker pool at its least, ...
```

### On two nodes

Each `e2-standard-4` node had about 3.3 CPUs free: 3392m on one and 3203m on the other. That is less than the 4950m the platform asks for with `tenir onboard`'s charter, so the platform could not fit on one node, and its pods spread over both. After the build, `kubectl get pods -A -o wide` showed none Pending:

| Node | The platform's pods there |
| --- | --- |
| The first | Agent Substrate's database `postgres-0`, one of its two API servers and `atelet`; AX's server; the pod certificate controller; one worker; four of Argo CD's seven pods |
| The second | Agent Substrate's other API server, its controller, its two identity servers, its egress gateway, router and credential provider, and `atelet`; AX's database; two workers; the keeper; the install's Jobs; three of Argo CD's pods |

`atelet` ran on both nodes, and on both it loaded the nodes' image credential provider (`Loaded image credential providers … providers: ["auth-provider-gcp"]`). Each pulled from the private repository through it (`Resolved image credentials from credential provider`): the first node AX's canary image, the second the sample's wrapped image, for its two runs. Preflight adds the nodes' room together, and does not check that one node has room for the database, which asks 2010m CPU alone; here each node had.

### Agents on GKE

On 2026-12-19 the onboarding test with its agent part, `suite/onboard.sh --agent`, ran on a GKE cluster, from an empty cluster to an agent kept and called, with nothing done by hand: two commands typed by the test, 1 hour 17 minutes. The cluster had one node of 12 CPUs and 32 GB, Kubernetes 1.37.3. The registry was Artifact Registry, read as the rest of this guide describes. Agent Substrate was v1.0.1, as Tenir's pack installs it, and Tenir was the build of `main` at `5fa04b2`. The sample task was kept 16 minutes 33 seconds after the start. The test then took the [first-agent guide](first-agent.md)'s steps, with real pull requests on a private record: the charter's change, `tenir declare --agent`, the card, `tenir accept`, five of Tenir's pull requests approved as ops (15 minutes 58 seconds until the agent was placed), the trial and the callers let in, the door seen to serve it, and a scenario added, after which the agent was kept, 3 runs of 3.

What it showed:

- **Calls.** From a pod named in the agent's callers, through the door: `POST` gave `201` and `GET` `200`. From a pod the agent does not list: `403`. From a task of the same team named in `serve.callers`: its run got status `200` with the agent's answer.
- **Suspend and resume.** A session left idle for its `suspendAfter`, 10 minutes, was suspended. One `GET` resumed it with the note it had kept, 0.15 seconds from the request sent to the answer, in one request. Tenir's own proof read the agent's ready path 0.1 seconds after a suspend, within its `resumeWithin` of 8 seconds.
- **A new version.** A new image was placed beside the one that serves, proven by its scenarios, then given to new sessions. A session of the first version kept its note.
- **A replaced worker.** The worker pod that held a session was deleted. The next call of that session answered with its note 4 seconds later, from another worker.
- **The issuer.** The cluster's API server names its own issuer of service account tokens. Tenir read it, and the door's install carried it, as the [security model](../security-model.md#ax-and-agent-substrate) and the packs reference describe. This was the first run on a cluster whose issuer is not Kubernetes' own.

What the cluster needs, as found:

- **The snapshot store.** Cloud Storage's S3 interface still refuses Agent Substrate's uploads ([#184](https://github.com/tenir-dev/tenir/issues/184)), so the store was RustFS 1.0.7, run inside the cluster over plain HTTP, named through the charter's `snapshotStorage` settings.
- **The database volume.** Agent Substrate's database volume asks for 500Gi unless the charter names a size, and a cloud account's disk quota may refuse that. In 0.9.0 the build then waits 30 minutes and is undone without saying why ([#361](https://github.com/tenir-dev/tenir/issues/361)); releases after it say why, while the build waits and in the undo. The charter of this run named `databaseVolume: { size: "50Gi" }`.
- **Room.** With the sample task, the agent, the task that calls it and the draft's room, the worker pool grew to five workers, and the whole platform asked for about 7 CPUs.
- **Workflow minutes.** A private record on GitHub's runners spends the account's workflow minutes for every change the gate judges. When the minutes run out, the gate's run does not start, and the status still says that the pull request waits for the gate ([#367](https://github.com/tenir-dev/tenir/issues/367)).

The same day, the same test ran again with the release's candidate build, `tenir 0.9.0`, on a new cluster of the same shape, with nothing done by hand. The sample task was kept 15 minutes 37 seconds after the start, and all twelve steps of the agent part passed. The idle session resumed with its note 0.16 seconds from the request sent to the answer.

These runs did not show more than one node (a session resumed on another node), a store outside the cluster or over TLS, Cloud Storage as the store, the 8-second promise under load or with a large image, callers outside the cluster, or a second team's agent. A new version going back, held, refused or failing its proof is shown by the keeper's own tests only.

## 5. Upgrade

A newer Tenir release can pin newer components. The keeper then moves itself and the platform, one pull request per step. [Upgrading](upgrading.md) explains how. On GKE:

**First, copy the new release's images** into your registry, with the new release's `tenir`:

```bash
tenir copy-images --to <region>-docker.pkg.dev/<project>/<repository> \
  --registry-config registry-push.json --from-layouts tenir-images
```

`tenir copy-images` copies Tenir's own image last, and the keeper finds the new release by that image's tag, so it opens nothing before the other images are in. The keeper also moves a component only once your registry holds every image its plan pins; until then, `tenir status` names the missing images. In the test the copy ended like this, after 131 seconds:

```text
21 images: 11 copied, 10 there already, 0 failed.
```

**Then approve the pull requests as they come.** In the test, from Agent Substrate v1.0.0 to v1.0.1, they came in this order:

1. `Move tenir <version>: the image step`, then `the keeper step`: Tenir moves itself first.
2. `Move agent-substrate v1.0.1:` the steps `certificates`, `node-agent`, `pause`, `worker-pools`, `backup`, `api-server`, `controller`, `network`, `sandbox-config`, `rest` and `installer`.
3. `Move agent-substrate v1.0.1: done`. It needs no approval.

With the charter that `tenir init` writes, ops approve every step: 13 pull requests here. The workers moved before the backup, the backup ended before the API server moved, and the install's Job ran again only at the `installer` step. [Upgrading](upgrading.md#an-upgrade-on-gke) has the times.

**Follow it with `tenir status`.** It names the pull request that waits, and the step each component is at:

```text
$ tenir status
tenir: Tenir 0.7.900, waiting on #100, Move agent-substrate v1.0.1: the certificates step; 8 ticks, the last at 2026-12-04T02:25:44.477354705Z

Components
  NAME             VERSION       WHY
  argo-cd          v3.6.1        The cluster has no GitOps engine.
  agent-substrate  v1.0.0        Tasks run in gVisor sandboxes on Agent Substrate.
  tenir-workers    v1.0.0        The accepted workloads' runs, and AX's canary task.
  ax               28c414720e32  Tasks are AX tasks.
  tenir            v0.7.0        Tenir 0.7.900 is released. (changing: upgrade to v0.7.900, at its step keeper (upgrade-tenir-v0-7-900))

Open decisions
  #100 Move agent-substrate v1.0.1: the certificates step
    waits for approvals the charter asks for

Workloads
  NAME         STATE  WHY
  growth/echo  kept   its scenarios passed at 6af82cab0f70: says-its-goal: 2 of 2 runs passed, 2 needed
```

0.7.900 was a test build of Tenir, never released. While the runs are paused, from the `pause` step to the end, `tenir run` is refused with `409 Conflict`. This is by design. In the test, a run asked for 40 seconds after the end ran.

If a step fails, answering `retry` runs the step again: Tenir deletes its Jobs, then brings them back, so that they run anew, as [undo](upgrading.md#undo) says.

## 6. What is not proven on GKE

- More than two nodes, or nodes of other sizes. The sizes tried: two nodes of 4 vCPUs and 16 GB, one of 8 vCPUs and 32 GB, and one of 12 CPUs and 32 GB, in two runs.
- A sandbox snapshotted on one node and resumed on another. In the onboarding test, no snapshot was written, since Cloud Storage refused the upload. In the agents' runs, one node held every session.
- An upgrade that changes the database, as a minor release would. The tested upgrade was a patch release, so the schema stayed the same.
- An undo or a restore. No step failed in the tested upgrade ([#193](https://github.com/tenir-dev/tenir/issues/193)).
- A bucket of a real provider, over TLS. The tested store ran in the cluster over plain HTTP.
- Snapshots to Cloud Storage. The S3 way of step 2 ran with Cloud Storage's S3 interface, which refused the uploads ([#184](https://github.com/tenir-dev/tenir/issues/184)); the GCS way has not run. Through the charter's `snapshotStorage` settings, the agents' runs wrote their snapshots to RustFS in the cluster.
- What [Agents on GKE](#agents-on-gke) lists as not shown: the 8-second promise under load or with a large image, callers outside the cluster, a second team's agent.
- The step `images` reading a private mirror on the cluster ([#268](https://github.com/tenir-dev/tenir/issues/268)): the tested 0.8.2 read it as anyone, so it could not check the Artifact Registry repository.
- A Kubernetes other than GKE, on Google or anywhere else, apart from kind.

## Remove Tenir

```bash
tenir onboard down --context gke_<project>_<zone>_<cluster>
```

It asks first, unless you pass `--yes`. In the test it said:

```text
Removed from tenir, through the context <context>: Application argocd/tenir-system, Application argocd/tenir-apps, AppProject argocd/tenir-system, AppProject argocd/tenir-apps, Namespace tenir-system, ClusterRoleBinding tenir-reader, ClusterRole tenir-reader. The cluster, the registry and the record stay, and tenir onboard installs Tenir again.
```

With `tenir-system` went the registry's Secrets that you made there in [step 4](#4-onboard), `tenir-registry-push` and `tenir-registry-read`, which 0.8.2 did not say. To install Tenir again, make them again first. In the test, `tenir onboard` run again stopped at the step `install` on preflight's finding, which named them but gave no command ([#269](https://github.com/tenir-dev/tenir/issues/269)). `tenir onboard down` now names them among what goes, and the finding gives the `kubectl` commands that make them.

It removes Tenir only, not the platform. These stay:

- the platform's namespaces: `argocd`, `ate-system`, `ax-system`, `podcertificate-controller-system`, `tenir-install`, `tenir-workers` and `tenir-runs-<team>`, with their volumes, the database's disk among them;
- the images in your registry, and the bucket;
- the record repository and the two apps on GitHub.

[Uninstalling](uninstalling.md) says what each of these does and how to remove it. To remove everything Google holds, run `tofu destroy` with the same variables, in the folder that holds the state. GKE keeps the disks of the volumes when a cluster is deleted, so the tested setup's clean-up deleted those disks too. Check for them.

## Related

- [Quickstart](../quickstart.md): the same steps on any cluster.
- [Upgrading Tenir and the platform](upgrading.md)
- [How the upstream projects behave](../reference/upstream.md), for snapshot storage and private images
- [Security model](../security-model.md#not-yet-proven): what is not yet proven, everywhere
