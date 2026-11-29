# Releasing

How a release of Tenir is made, and what it carries. Releases are made by the release workflow from a tag; nobody builds or uploads release artifacts by hand.

## What a release carries

- `tenir-<version>-linux-amd64.tar.gz`, `tenir-<version>-linux-arm64.tar.gz` and `tenir-<version>-darwin-arm64.tar.gz`, each holding the `tenir` binary;
- `SHA256SUMS`, the checksums of those archives;
- the keeper's image, `ghcr.io/tenir-dev/tenir`, for linux/amd64 and linux/arm64, named by digest in the release notes;
- the packs, inside the binary and the image: a release and its pins are one thing;
- on `dl.tenir.dev`, once its store is set up, the three archives, `SHA256SUMS` and `install.sh` under `v<version>/`, and at the root the newest release's `install.sh` and a file `latest` that names it. `curl -fsSL https://dl.tenir.dev/install.sh | bash` installs from there.

## Making a release

1. Update `version` in the workspace's `Cargo.toml` and move the `[Unreleased]` entries of [CHANGELOG.md](../../CHANGELOG.md) under the new version, in a pull request.
2. Once it is merged and CI is green on `main`, tag that commit and push the tag:

   ```bash
   git tag -s v0.4.1 -m "Tenir 0.4.1"
   git push origin v0.4.1
   ```

3. The release workflow checks that the tag matches the version in `Cargo.toml`, runs the full CI on the tagged commit, builds the binaries and the image, and publishes the release only if every step passed. Then it copies the release to `dl.tenir.dev`.

A tag whose release failed is never moved. That version is skipped, and the next patch release replaces it, with notes that say so.

A manual run of the release workflow builds everything and publishes nothing, which is how a change to the workflow itself is tried.

## The acceptance run

`suite/acceptance.sh <tag>` runs a published release through the gate's proofs, every scenario of a full run, the live tests and the console scenario, with the release's own artifacts; its opening comment says what it needs. A release's acceptance needs every scenario run, `conflict-allocation` and `engine-eval` among them, so it runs on a machine whose node kernel counts memory pressure (PSI). On a kernel that does not, the suite reports those two as not run, and the acceptance fails. It ends with the onboarding test, `suite/onboard.sh`, which installs the release with its line from `dl.tenir.dev` and runs `tenir onboard` until the sample task is kept. That needs the test's seed in `TENIR_ONBOARD_SEED`, and its record in `TENIR_ONBOARD_RESET`, which the test resets, as [Testing](testing.md#the-onboarding-test) says.

## dl.tenir.dev

The release workflow's last job, `downloads`, copies each release to the store behind `dl.tenir.dev` with [`scripts/publish-downloads.sh`](../../scripts/publish-downloads.sh): the release's own files under `v<version>/` first, read back and checked against `SHA256SUMS`, then the root. The root moves only to a release newer than the one it names, and never to a pre-release, so a release that failed earlier, or an older one copied again, leaves it as it was. A version's files are copied once: other sums under the same version are refused. While the store's key is not set, the job says so in a notice and copies nothing.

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

After the next release, `curl -fsSL https://dl.tenir.dev/install.sh | bash` installs it on a machine with no GitHub sign-in. [Testing](testing.md#the-install-line) says how the line and the copy are tested.

## The packs' images

Tenir builds some of the images its packs pin from upstream source, because upstream publishes none for the architectures or the form Tenir needs:

- `.github/workflows/pack-ax.yml` builds AX's server, task runner, CLI and runner layer at the commit the AX pack pins;
- `.github/workflows/pack-substrate.yml` builds Agent Substrate's installer image from a release tag.

Each publishes the images by digest and opens a pull request that writes the new digests into the pack. CI's `packs` job checks that every digest a pack pins exists. `.github/workflows/pack-export.yml` saves the pinned images as OCI layouts, for a machine that has to push them into a local registry.
