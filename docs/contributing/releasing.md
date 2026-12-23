# Releasing

How a release of Tenir is made, and what it carries. Releases are made by the release workflow from a tag; nobody builds or uploads release artifacts by hand.

## What a release carries

- `tenir-<version>-linux-amd64.tar.gz`, `tenir-<version>-linux-arm64.tar.gz` and `tenir-<version>-darwin-arm64.tar.gz`, each holding the `tenir` binary;
- `SHA256SUMS`, the checksums of those archives;
- the keeper's image, `ghcr.io/tenir-dev/tenir`, for linux/amd64 and linux/arm64, named by digest in the release notes;
- the packs, inside the binary and the image: a release and its pins are one thing;
- on `dl.tenir.dev`, once its store is set up, the three archives, `SHA256SUMS` and `install.sh` under `v<version>/`, and at the root the newest release's `install.sh` and a file `latest` that names it. `curl -fsSL https://dl.tenir.dev/install.sh | bash` installs from there.

## Making a release

1. Update `version` in the workspace's `Cargo.toml` and move the `[Unreleased]` entries of [CHANGELOG.md](../../CHANGELOG.md) under the new version, in a pull request. The version's entry is the release's notes, after the line that names the image by digest, as `scripts/release-notes.sh` writes them: its opening paragraph says what moving to it asks, and it lists what the release does not do yet. The docs also name the release in places that change with the version, which the same pull request changes: the install lines of the README, the version lines, the `follows --at-least` example and the image tag of the CLI reference, the pin table of the upgrading guide, the `tenir` row of the packs reference, the uninstalling guide's sentence on the release's commands, and the example tags in the section on Tenir's images as files; `git grep -n '<the last release>' -- README.md docs`, with the previous release's version in place of the words, finds them, and the mentions that name a run that happened, or an older release, stay. From its opening until the tag, nothing else merges into `main`, so that what is tried is what is tagged.
2. Once CI is green on it, build the candidate from its head, a manual run of the release workflow with candidate set, and run its acceptance, below:

   ```bash
   gh workflow run release.yml --repo tenir-dev/tenir --ref <its branch> -f candidate=true
   ```

3. Once the acceptance has passed, squash-merge the pull request, check that the merge commit's tree is the tree of the head that was tried, and tag the merge commit:

   ```bash
   git tag -a v0.4.1 -m "Tenir 0.4.1"
   git push origin v0.4.1
   ```

   The tags so far are annotated and not signed. `git tag -s` makes a signed one instead, where the person who tags has a signing key set up.

4. The release workflow checks that the tag matches the version in `Cargo.toml`, runs the full CI on the tagged commit, builds the binaries and the image, and publishes the release only if every step passed. Then it copies the release to `dl.tenir.dev`.

A tag whose release failed is never moved. That version is skipped, and the next patch release replaces it, with notes that say so.

A manual run of the release workflow builds everything and publishes nothing, which is how a change to the workflow itself is tried. With candidate set, it builds the macOS binary too, and keeps the files the release would publish, as the artifact `candidate`, and its image, as the OCI layout `image`, for 7 days. A tagged release keeps its image as the OCI layout `image` too, for 90 days, the longest GitHub allows.

## Tenir's images as files

Tenir's images, its own and those its packs build, are public packages on `ghcr.io/tenir-dev`. `tenir onboard` and `tenir copy-images` copy them from there into your registry, with no sign-in.

For a machine that cannot reach `ghcr.io`, the workflow `.github/workflows/release-images.yml`, started by hand, exports them as files. It makes one artifact, `tenir-images-<version>`, that holds Tenir's own image of a release and every image the packs pin at the commit it runs on, but the model server, each an OCI layout in a folder of its own with a `REFERENCE` file that names it. The model server is left out for its size: it is public, and `tenir copy-images` reads it from its own registry. The artifact is kept for 90 days. Start the workflow on the release's tag, or on `main` for main's pins, with the version whose image it takes; it defaults to the workspace's version:

```bash
gh workflow run release-images.yml --repo tenir-dev/tenir --ref v0.9.0 -f release=0.9.0
gh run download --repo tenir-dev/tenir --name tenir-images-0.9.0 --dir tenir-images
tenir copy-images --to registry.example.com/acme --registry-config push.json --from-layouts tenir-images
```

Starting the workflow needs write access to `tenir-dev/tenir`, and `gh run download` needs a GitHub sign-in. Carry the folder to the machine that copies, and copy from it into your mirror with `tenir copy-images --from-layouts tenir-images`. Every manifest and blob is checked against its digest as it is read.

## The acceptance run

`suite/acceptance.sh <tag>` runs a release through the gate's proofs, every scenario of a full run, the live tests, the console scenario and the onboarding test, with the release's own artifacts; its opening comment says what it needs. Before the tag, `--candidate <run>` runs it on a candidate's files and image instead, on the commit the run was made from. `--only <part>`, given once or more, runs the parts named: `gate`, `cluster`, `contract` and `onboarding`.

A release's acceptance needs every scenario run, `conflict-allocation` and `engine-eval` among them, so the scenarios run where the nodes' kernel counts memory pressure (PSI). Where it does not, the run stops before the scenarios. GitHub's Linux runner counts it; Rancher Desktop's VM does not. The onboarding test and the live contract test need the keys and the onboarding test's seed, which stay on the machine that holds them. So the run is split, and its parts can run at once:

- **The cluster**, on GitHub's runner. The suite workflow, started with the candidate's run, runs `suite/acceptance.sh v<version> --candidate <run> --only cluster`: every scenario of a full run, the live tests but the contract test, and the console scenario in the runner's Chrome. It keeps the logs as the artifact `acceptance-logs`.

  ```bash
  gh workflow run suite.yml --repo tenir-dev/tenir --ref <its branch> -f candidate=<run>
  ```

- **The rest**, on the machine that holds the keys and the seed: `suite/acceptance.sh v<version> --candidate <run> --except cluster` runs the gate's proofs, the live contract test, and the onboarding test, `suite/onboard.sh`. The onboarding test copies the packs' images from `ghcr.io/tenir-dev`, without signing in. The onboarding test installs the candidate with its line, from the candidate's files served on that machine, and runs `tenir onboard` until the sample task is kept. It needs the test's seed in `TENIR_ONBOARD_SEED`, and its record in `TENIR_ONBOARD_RESET`, which the test resets, as [Testing](testing.md#the-onboarding-test) says. The candidate's image goes to `TENIR_IMAGE_REPOSITORY`, a repository that the gate's runner can pull, such as a registry on that machine.

Without `--only` or `--except`, one machine runs every part. For a published release, the onboarding test installs from `dl.tenir.dev`.

As the suite workflow is written, the cluster part tries no agent and cannot pass ([#369](https://github.com/tenir-dev/tenir/issues/369)). It runs on one node, where a full run leaves the seven agent scenarios out without counting them as not run, and its scenarios include `rebuild-from-record`, which failed there for want of room and has no recorded pass on GitHub's runners: it needs about 6 CPUs and a runner has 4, as [Testing](testing.md#the-end-to-end-suite) says. The onboarding part cannot ask for the onboarding test's agent part either. So 0.9.0 was tried another way before its tag. The suite workflow ran the scenarios on its code, with kind clusters of two nodes: 25 of the 26 passed, and `rebuild-from-record` failed for want of room. The onboarding test with its agent part, `suite/onboard.sh --agent`, took a GKE cluster from empty to an agent kept and called with the candidate's `tenir 0.9.0`, and every step passed.

## dl.tenir.dev

The release workflow's last job, `downloads`, copies each release to the store behind `dl.tenir.dev` with [`scripts/publish-downloads.sh`](../../scripts/publish-downloads.sh): the release's own files under `v<version>/` first, read back and checked against `SHA256SUMS`, then the root. The root moves only to a release newer than the one it names, and never to a pre-release, so a release that failed earlier, or an older one copied again, leaves it as it was. A version's files are copied once: other sums under the same version are refused. While the store's key is not set, the job says so in a notice and copies nothing. `dl.tenir.dev` is public, so the job runs only for a public repository: a release made while the repository is private copies nothing to it.

The store is a Cloudflare R2 bucket, written through the S3 API. It is set up once:

1. In Cloudflare, an R2 bucket, such as `tenir-dl`, with the custom domain `dl.tenir.dev` connected, so that anyone may read it there. Its `r2.dev` address stays off.
2. An R2 API token with Object Read & Write on that bucket alone. It gives an Access Key ID and a Secret Access Key.
3. In `tenir-dev/tenir`, the environment `downloads`, which only tags matching `v*` may deploy from, with:
   - the secrets `DL_S3_ACCESS_KEY_ID` and `DL_S3_SECRET_ACCESS_KEY`, the token's two halves;
   - the variables `DL_S3_ENDPOINT`, which is `https://<account ID>.r2.cloudflarestorage.com`, and `DL_S3_BUCKET`, the bucket's name.

A release that runs before the environment exists creates it empty, and copies nothing. Once it is set up, a release already published can be copied under a test folder from a machine that has the token, which writes nothing at the root of the bucket:

```bash
gh release download v0.6.2 --repo tenir-dev/tenir --dir dist --pattern 'tenir-*.tar.gz' --pattern SHA256SUMS
cp scripts/install.sh dist/install.sh
DL_S3_PREFIX=test DL_S3_BUCKET=tenir-dl AWS_DEFAULT_REGION=auto AWS_ENDPOINT_URL=https://<account ID>.r2.cloudflarestorage.com \
  AWS_ACCESS_KEY_ID=... AWS_SECRET_ACCESS_KEY=... scripts/publish-downloads.sh 0.6.2 dist
TENIR_DOWNLOAD_URL=https://dl.tenir.dev/test bash dist/install.sh
```

Once a release is copied there, `curl -fsSL https://dl.tenir.dev/install.sh | bash` installs it on a machine with no GitHub sign-in. [Testing](testing.md#the-install-line) says how the line and the copy are tested.

## The packs' images

Tenir builds some of the images its packs pin from upstream source, because upstream publishes none for the architectures or the form Tenir needs:

- `.github/workflows/pack-ax.yml` builds AX's server, task runner, CLI and runner layer at the commit the AX pack pins;
- `.github/workflows/pack-substrate.yml` builds Agent Substrate's installer image from a release tag.

Each publishes the images by digest and opens a pull request that writes the new digests into the pack. CI's `packs` job checks that every digest a pack pins exists. `.github/workflows/pack-export.yml` saves the pinned images as OCI layouts, for a machine that has to push them into a local registry.
