# 0015. The user picks the storage and the registry, and Tenir uses them as given

This record explains why Tenir takes the snapshot store and the registry as the user's configuration, used with the user's own credentials, instead of choosing a kind of either. It is for contributors who change the charter, onboarding, preflight or a pack's settings.

- **Status:** Accepted
- **Date:** 2026-12-06 (proposed), 2026-12-09 (accepted)

## Context

Tenir needs two things from the infrastructure around a cluster:

- an object store, where Agent Substrate keeps sandbox snapshots;
- a registry, which Tenir pushes each team's wrapped image to, and which a cluster may want every image pulled from.

Until this record, Tenir chose both for the user.

**Snapshots.** The charter's `snapshotStorage` describes an S3-compatible bucket and nothing else ([#153](https://github.com/tenir-dev/tenir/pull/153)). `tenir onboard` and `tenir install --snapshot-keys` read the bucket's keys from a file and write them to the Secret `ate-snapshot-store-keys`, and preflight signs its own S3 request with them. The same change removed native Google Cloud Storage, which is Agent Substrate's default. So on GKE, the store the cluster's own cloud offers is the one that does not work: GCS, reached through its S3 interface, refuses the upload's signature ([#184](https://github.com/tenir-dev/tenir/issues/184)). The S3 path is also weaker than the one it replaced. Agent Substrate's own GCS setup runs each snapshot transfer on a token scoped to one actor. S3 has no such credential, so every node holds a key to the whole bucket.

**Registry.** The charter already leaves the registry to the user: `mustReuse.registry` is optional. Onboarding does not. It stops when no registry is named, copies every image of the release into it, several GB, and reads push and read credentials from files in Tenir's own format, a Docker configuration's `auths` or `<user>:<token>`, with credential helpers refused. From those files it writes the Secrets `tenir-registry-push`, `tenir-registry-read` and `tenir-registry-pull`.

Each of these choices is a list that Tenir would have to keep: a schema, a check and a credential format for every store and every registry that people use. Adding GCS next, then the store after it, never ends.

## Decision

The user picks the storage and the registry, passes them to Tenir as configuration, and Tenir uses them with the permissions the user set.

1. **Settings pass through in the consumer's own terms.** The charter carries the settings of the component that uses them, under the names that component gives them, and Tenir hands them over unchanged. For snapshots, these are Agent Substrate's storage settings and the environment of its object-store plugin. The settings are the installer's `storage.` group (`storage.snapshotLocation`, `storage.bucketName`, `storage.transferGSAName`) and `gcp.projectID`, which the transfer account's email is built in. The environment is `ATE_STORAGE_BACKEND` and the variables its backend reads. Tenir keeps no list of providers and no schema of any one.
2. **Credentials stay the user's.** The user makes each credential, with the rights they choose, where the component that reads it runs: a Secret in that namespace, which the charter names, an identity bound to the component's service account, or the nodes' own credentials. Tenir reads no key file and writes no credential Secret for a store or a registry. Onboarding says what to make and where, and waits until it is there.
3. **A registry only where Tenir needs one.** Pack images run from the references the release pins, unless the charter names a registry to pull them from. Copying them there is the user's step, with `tenir copy-images` if they want it, and not a step of onboarding. Tenir needs a registry only for what it builds, the wrapped images: the charter names that registry and the Secret that may push to it.
4. **Checks confirm, never choose.** Preflight checks what it can judge without knowing the provider: that the settings are given, and that each Secret the charter names exists. It never refuses a store or a registry for its kind. The first snapshot that Agent Substrate writes proves the store works, and when it fails, Tenir shows the plugin's own error.
5. **What the consumer cannot speak is upstream's limit.** Which stores Agent Substrate's plugin speaks is upstream's to say. A store it does not speak, or a fault in how it speaks one, such as [#184](https://github.com/tenir-dev/tenir/issues/184), is for upstream to fix, not for Tenir to work around one provider at a time. Tenir's patch of upstream's base manifests stays: upstream sets the backend to `gcs` as a literal there, and the patch is what lets the user's setting reach the plugin at all ([Snapshot storage](../reference/upstream.md#snapshot-storage)).

## Consequences

### Good

- Any store that Agent Substrate's plugin speaks, and any registry the cluster can reach, works without a change to Tenir.
- On GKE, Agent Substrate's own GCS setup works again, with a token for each actor and no static key on the nodes.
- Tenir holds no key to the user's store or registry that the user did not put on the cluster, and onboarding reads no key file.
- A cluster that can pull from where the images are published starts its first build without copying several GB first.

### Bad

- The user does more before the first build: the bucket, and its credentials, as identity bindings or as Secrets in the namespaces that read them. Onboarding guides each step but no longer makes them from files.
- Preflight no longer says that the bucket answers before the build. A wrong setting shows at the first snapshot Agent Substrate writes, after the build.
- Settings that pass through are not read by Tenir's schema, so a wrong variable name is not caught there. The gate still holds every change to them for ops.
- Records written before this decision carry today's `snapshotStorage` (`endpoint`, `bucket`, `region`) and rely on Secrets that onboarding wrote. Tenir keeps reading that form, as the same settings, until ops write the new one, and leaves those Secrets in place.

## Alternatives considered

- **One store for every cluster, S3, as [#153](https://github.com/tenir-dev/tenir/pull/153) chose.** One path to build and test. It fails on GKE, puts a bucket-wide key on every node, and still asks Tenir to grow for every store that differs.
- **Add stores one at a time, GCS next.** Each is a schema, a check and a credential format in Tenir, and there is no last one.
- **Keep onboarding making credentials from files.** Fewer steps for the user, and Tenir reading and writing keys it has no need to hold.
