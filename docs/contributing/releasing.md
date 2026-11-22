# Releasing

How a release of Tenir is made, and what it carries. Releases are made by the release workflow from a tag; nobody builds or uploads release artifacts by hand.

## What a release carries

- `tenir-<version>-linux-amd64.tar.gz`, `tenir-<version>-linux-arm64.tar.gz` and `tenir-<version>-darwin-arm64.tar.gz`, each holding the `tenir` binary;
- `SHA256SUMS`, the checksums of those archives;
- the keeper's image, `ghcr.io/tenir-dev/tenir`, for linux/amd64 and linux/arm64, named by digest in the release notes;
- the packs, inside the binary and the image: a release and its pins are one thing.

## Making a release

1. Update `version` in the workspace's `Cargo.toml` and move the `[Unreleased]` entries of [CHANGELOG.md](../../CHANGELOG.md) under the new version, in a pull request.
2. Once it is merged and CI is green on `main`, tag that commit and push the tag:

   ```bash
   git tag -s v0.4.1 -m "Tenir 0.4.1"
   git push origin v0.4.1
   ```

3. The release workflow checks that the tag matches the version in `Cargo.toml`, runs the full CI on the tagged commit, builds the binaries and the image, and publishes the release only if every step passed.

A tag whose release failed is never moved. That version is skipped, and the next patch release replaces it, with notes that say so.

A manual run of the release workflow builds everything and publishes nothing, which is how a change to the workflow itself is tried.

## The packs' images

Tenir builds some of the images its packs pin from upstream source, because upstream publishes none for the architectures or the form Tenir needs:

- `.github/workflows/pack-ax.yml` builds AX's server, task runner, CLI and runner layer at the commit the AX pack pins;
- `.github/workflows/pack-substrate.yml` builds Agent Substrate's installer image from a release tag.

Each publishes the images by digest and opens a pull request that writes the new digests into the pack. CI's `packs` job checks that every digest a pack pins exists. `.github/workflows/pack-export.yml` saves the pinned images as OCI layouts, for a machine that has to push them into a local registry.
