# Releasing

How a release of Tenir is made, and what it carries. Releases are made by the release workflow from a tag; nobody builds or uploads release artifacts by hand.

## What a release carries

- `tenir-<version>-linux-amd64.tar.gz`, `tenir-<version>-linux-arm64.tar.gz` and `tenir-<version>-darwin-arm64.tar.gz`, each holding the `tenir` binary;
- `SHA256SUMS`, the checksums of those archives;
- the keeper's image, `ghcr.io/tenir-dev/tenir`, for linux/amd64 and linux/arm64, named by digest in the release notes;
- the packs, inside the binary and the image: a release and its pins are one thing;
- on `dl.tenir.dev`, once its store is set up, the three archives, `SHA256SUMS` and `install.sh` under `v<version>/`, and at the root the newest release's `install.sh` and a file `latest` that names it. `curl -fsSL https://dl.tenir.dev/install.sh | bash` installs from there.

## Making a release

You need write access to `tenir-dev/tenir` and [`gh`](https://cli.github.com), signed in. The examples release 0.9.1 from a branch named `release-0.9.1`; put your version and branch in their place. Set aside an afternoon. Nearly all of it is waiting: about 20 minutes for the candidate, about as long for its acceptance on GitHub, and the checks that need keys beside it.

Three words come back on this page. The *candidate* is the release as it would be published, built before its tag and shown to nobody. Its *acceptance* tries every check Tenir has on it. The *table* is what the acceptance leaves you to read.

### 1. Open the release's pull request

On a branch from `main`:

1. Set `version` in the workspace's `Cargo.toml`, and run `cargo check` so that `Cargo.lock` follows.
2. In [CHANGELOG.md](../../CHANGELOG.md), move the `[Unreleased]` entries under the new version. This entry becomes the release's notes. Its opening paragraph says what moving to the release asks of its users, and it lists what the release does not do yet.
3. Change the docs that name the last release. This finds them:

   ```bash
   git grep -n '0\.9\.0' -- README.md docs
   ```

   Change the README's install lines, the version lines, the `follows --at-least` example and the image tag of the CLI reference, the pin table of the upgrading guide, the `tenir` row of the packs reference, the uninstalling guide's sentence on the release's commands, and the example tags on this page. Leave a mention that tells of a run that happened, or of an older release.

Open the pull request and wait until CI is green. From here until the tag, merge nothing else into `main`: what you tag must be what was tried.

### 2. Build the candidate

```bash
gh workflow run release.yml --repo tenir-dev/tenir --ref release-0.9.1 -f candidate=true
gh run list --repo tenir-dev/tenir --workflow release.yml --limit 1
```

The second command shows the run and its number, the ID, which the next step needs. The run takes 20 to 30 minutes. It builds everything the release would publish, publishes none of it, and keeps it for 7 days.

One of its files is built on a Mac. When GitHub has no Mac free, it cancels the job `macos` after about 20 minutes, and the run fails. Choose *Re-run failed jobs* on the run's page: what was already built stays, and the number stays the same.

### 3. Run its acceptance

```bash
gh workflow run suite.yml --repo tenir-dev/tenir --ref release-0.9.1 -f candidate=<the candidate's run>
gh run list --repo tenir-dev/tenir --workflow suite.yml --limit 1
```

Start it from the commit the candidate was built from. Any other is refused in the first minutes.

It takes 20 to 25 minutes. The groups of checks run side by side, each on a machine of its own. In its first minutes, each kind of machine says how large it is; if one is too small for its work, an error on the run's page says so and names what it leaves out. Nothing needs you until the end. Then the table stands on the run's page, under the jobs, and in its artifact `acceptance-table`.

GitHub's machines do not hold the keys of the live contract test and the onboarding test. The table lists those checks as not run, so this run alone never accepts a release. Someone who holds the keys runs them on their own machine, from the candidate's commit, with the number of the run you just started:

```bash
suite/acceptance.sh v0.9.1 --candidate <the candidate's run> --only keys --github <the acceptance's run>
```

This can run at the same time. It tries the checks that need the keys, waits for GitHub's run, and prints one table that holds both. That is the table you decide on. [What the keys part needs](#what-the-keys-part-needs) is below.

### 4. Read the table

Every check has one line, whether it ran or not:

- **passed**: it ran on this candidate and held.
- **failed**: it ran and did not hold. The reason stands beside it.
- **not run**: nobody has tried it on this candidate. The reason stands beside it. It counts as much as a failure.

The last line is the verdict, *accepted* or *not accepted*. A release is accepted when every check passed, and only then. There is nothing to weigh: if the table says not accepted, do not tag.

What to do then depends on the reason:

- **The candidate is at fault.** Fix it in the pull request, then start again from step 2. A new commit needs a new candidate, and no result carries over from the old one.
- **Something outside it failed**, such as a download. On the run's page, choose *Re-run failed jobs*. Only the groups that did not pass run again, and the table says which checks passed on a later try.
- **The machine was too small, or the time ran out.** Change what the group asks for in [`suite/acceptance/groups.yaml`](../../suite/acceptance/groups.yaml), as [The acceptance run](#the-acceptance-run) says. Never take the check out.

When a reason is not enough, the artifact `acceptance-logs-<group>` holds the group's logs. Each check has a log of its own. After a failure, `cluster/<check>.txt` holds the cluster at that moment, and `cluster/events.txt` everything the cluster reported from the start.

### 5. Merge and tag

Once the table says *accepted*, squash-merge the pull request. Then check that `main` holds what was tried. The two commands must print the same line:

```bash
git fetch origin
git rev-parse <the candidate's commit>^{tree}
git rev-parse origin/main^{tree}
```

Tag the merge commit:

```bash
git tag -a v0.9.1 -m "Tenir 0.9.1" origin/main
git push origin v0.9.1
```

The tags so far are annotated and not signed. `git tag -s` makes a signed one, where the person who tags has a signing key set up.

### 6. Watch it publish

The tag starts the release workflow. It checks that the tag matches the version in `Cargo.toml`, runs the full CI on the tagged commit, builds the binaries and the image, and publishes the release only if every step passed. Then it copies the release to `dl.tenir.dev`. Check that the new version is what a stranger gets:

```bash
curl -fsSL https://dl.tenir.dev/latest
```

If the workflow failed before the release was published, never move the tag. That version is skipped: the next patch release replaces it, and its notes say so.

## The acceptance run

[`suite/acceptance/groups.yaml`](../../suite/acceptance/groups.yaml) is the one place that says where each check runs. It puts the checks in groups. Each group has a machine to itself and runs beside the others, and the file gives its runner, the CPUs and memory it needs, its cluster's nodes, its time and its checks. A scenario that no group names fails the suite's own tests, so a new one cannot be forgotten.

To move the acceptance to another kind of machine, change `runner` at the top of that file. A group can name a runner of its own. A private repository's `ubuntu-latest` has 2 CPUs where a public one's has 4, so when a repository turns private this line has to name a runner with 4 CPUs and 16 GB.

What it uses, measured on the code after 0.9.0 between 22 and 24 December 2026:

| | Machines | Machine-minutes | From start to end |
| --- | --- | --- | --- |
| The candidate | 14, one of them a Mac for 17 minutes | 82 | 20 to 30 min |
| Its acceptance | 21, the groups' with 4 CPUs and 16 GB | 283 | 21 min |

The longest groups are `agent-calls-agent` and `agent-version`, with 20 minutes each. GitHub runs 20 jobs at once for the whole organisation, and the acceptance's 18 groups take nearly all of them: when other runs hold machines, some groups wait for one, and the run takes longer. No group used more than 6 GB of memory, or more than two CPUs on average. The 4 CPUs are for what the platform's pods ask for: one pod of Agent Substrate asks for just over 2 CPUs by itself, so no node of a 2-CPU machine takes it.

A group stops at the first failure that leaves nothing to learn from the checks after it: when the platform cannot be built, the table gives the reason once, and the checks that needed the platform are not run. Runs of candidates wait for each other, all in one line.

To try one check on a candidate, name it. Everything else is then not run, so such a run accepts nothing:

```bash
gh workflow run suite.yml --repo tenir-dev/tenir --ref release-0.9.1 -f candidate=<run> -f scenarios=first-task
```

### On one machine

`suite/acceptance.sh v0.9.1` runs every group, one after another, on a machine with Docker, and prints the same table. With no `--candidate` it tries a published release, from a checkout of its tag. `--only <group>` runs one group. The nodes' kernel must count memory pressure (PSI): GitHub's Linux runner does, Rancher Desktop's VM does not, and there `conflict-allocation` and `engine-allocation` are not run. The script's opening comment says what else it needs.

### What the keys part needs

- The live contract test, `contract`, needs the `tenir` app's key and a repository, in the variables that [`suite/live.sh`](../../suite/live.sh) names.
- The onboarding test, `onboarding`, installs the candidate with its install line and runs `tenir onboard` until the sample task is kept. It needs its seed in `TENIR_ONBOARD_SEED` and its record in `TENIR_ONBOARD_RESET`, which the test resets. `TENIR_ONBOARD_WHERE` says which cluster, registry and bucket it uses, and the candidate's image goes to `TENIR_IMAGE_REPOSITORY`, a repository that the gate's runner can pull. [Testing](testing.md#the-onboarding-test) explains each.
- `onboarding-agent` goes on from there to an agent, kept and called. It needs the sample images, which the workflow `sample-images` builds, in a folder that `TENIR_ACCEPTANCE_SAMPLES` names:

  ```bash
  gh run download <run> --repo tenir-dev/tenir --name sample-images --dir samples
  ```

A check whose needs are not met is not run, and its line says what was missing.

## What the release workflow keeps

A manual run of the release workflow builds everything and publishes nothing, which is also how a change to the workflow itself is tried. With `candidate` set, it builds the macOS binary too, and keeps the files the release would publish, as the artifact `candidate`, its image, as the OCI layout `image`, and the suite that tries them, as `suite`, for 7 days. A tagged release keeps its image as the OCI layout `image` too, for 90 days, the longest GitHub allows.

## Tenir's images as files

Tenir's images, its own and those its packs build, are public packages on `ghcr.io/tenir-dev`. `tenir onboard` and `tenir copy-images` copy them from there into your registry, with no sign-in.

For a machine that cannot reach `ghcr.io`, the workflow `.github/workflows/release-images.yml`, started by hand, exports them as files. It makes one artifact, `tenir-images-<version>`, that holds Tenir's own image of a release and every image the packs pin at the commit it runs on, but the model server, each an OCI layout in a folder of its own with a `REFERENCE` file that names it. The model server is left out for its size: it is public, and `tenir copy-images` reads it from its own registry. The artifact is kept for 90 days. Start the workflow on the release's tag, or on `main` for main's pins, with the version whose image it takes; it defaults to the workspace's version:

```bash
gh workflow run release-images.yml --repo tenir-dev/tenir --ref v0.9.0 -f release=0.9.0
gh run download --repo tenir-dev/tenir --name tenir-images-0.9.0 --dir tenir-images
tenir copy-images --to registry.example.com/acme --registry-config push.json --from-layouts tenir-images
```

Starting the workflow needs write access to `tenir-dev/tenir`, and `gh run download` needs a GitHub sign-in. Carry the folder to the machine that copies, and copy from it into your mirror with `tenir copy-images --from-layouts tenir-images`. Every manifest and blob is checked against its digest as it is read.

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
