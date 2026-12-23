#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# The acceptance of a release: every check Tenir has, on the release's own
# binary and image, and one table that says how each ended. Its last line is
# the verdict. suite/acceptance/groups.yaml names the checks, in groups, each
# with what its machine must have; docs/contributing/releasing.md says when
# to run it and how to read it.
#
# The suite workflow runs it on GitHub, a machine for each group:
#   gh workflow run suite.yml --ref <branch> -f candidate=<run>
# The group `keys` needs the gate's app key and the onboarding test's seed,
# which GitHub's machines do not have. It runs where they are, and with
# --github the table there holds both:
#   suite/acceptance.sh v1.2.3 --candidate <run> --only keys --github <suite run>
#
# usage: suite/acceptance.sh <tag> [--candidate <run>] [--only <group>]...
#                            [--except cluster] [--github <run>] [--no-table]
#   --candidate <run>  a manual run of the release workflow with candidate
#                      set, on the commit checked out here: its files and
#                      image stand for the release's, before the tag.
#   --only <group>     a group of groups.yaml, or `cluster` for all of those
#                      with a cluster; given more than once, each of them.
#   --except cluster   the groups without a cluster.
#   --github <run>     the suite workflow's run on the same candidate: its
#                      results go into the table, once it has ended.
#   --no-table         ends with the groups' own results.
#   Without --only or --except, every group, one after another.
# It ends with 0 when the release is accepted, 1 when a check failed, 3 when
# none did and some were not run, and 2 when it could not start.
# env:   TENIR_ACCEPTANCE_LOGS    where the logs, the results and table.md go
#                                 (default: the work directory's
#                                 logs-<version>).
#        TENIR_ACCEPTANCE_SCENARIOS  the checks to run, separated by spaces,
#                                 to try those alone. The others are not
#                                 run, so it accepts nothing.
#        TENIR_ACCEPTANCE_IMAGES  OCI layouts from the pack-export workflow,
#                                 run with release=<version>, for a machine
#                                 that cannot read ghcr.io/tenir-dev:
#                                 gh run download <run> -n pack-images -D <dir>
#        TENIR_ACCEPTANCE_SAMPLES the sample images, from the sample-images
#                                 workflow, with which the onboarding goes on
#                                 to an agent:
#                                 gh run download <run> -n sample-images -D <dir>
#        TENIR_SUITE_BIN          the suite, already built from this commit.
#        TENIR_SUITE_CHROME       the Chrome binary the console scenario
#                                 drives (default: macOS's Google Chrome).
#        TENIR_ONBOARD_SEED       the onboarding test's seed, and
#        TENIR_ONBOARD_RESET      its record, owner/name, which the test
#                                 resets: suite/onboard.sh says how.
#        TENIR_ONBOARD_WHERE      the cluster, the registry and the bucket
#                                 of the onboarding test, as the words
#                                 suite/onboard.sh takes for them.
#        TENIR_IMAGE_REPOSITORY   with --candidate, for the onboarding test:
#                                 a repository that the gate's runner can
#                                 pull and this machine can push to. The
#                                 candidate's image goes there under its
#                                 version, by its digest.
#        TENIR_CONTRACT_*         the live contract test's, as suite/live.sh
#                                 says.
# needs: gh signed in to read the release or the candidate's run, jq, and
#        cargo unless TENIR_SUITE_BIN is set. A group with a cluster needs
#        what suite/cluster/up.sh needs, crane, and for the group `faults`
#        Chrome; `keys` needs what suite/onboard.sh says.
set -euo pipefail
tag="${1:?the release tag, such as v1.2.3}"
shift
stop() {
  echo "$*" >&2
  exit 2
}
candidate="" only=() except="" github="" table=yes
while (($#)); do
  case "$1:${2:-}" in
  --candidate:?*) candidate="$2" ;;
  --only:?*) only+=("$2") ;;
  --except:cluster) except=cluster ;;
  --github:?*) github="$2" ;;
  --no-table:*)
    table=""
    shift
    continue
    ;;
  *) stop "unknown option: $*" ;;
  esac
  shift 2
done
((${#only[@]} == 0)) || [[ -z "${except}" ]] || stop "--only and --except do not go together"
version="${tag#v}"
suite="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "${suite}/.." && pwd)"
repository=tenir-dev/tenir
export TENIR_SUITE_WORK="${TENIR_SUITE_WORK:-${suite}/.tmp-acceptance}"
export TENIR_SUITE_CLUSTER="${TENIR_SUITE_CLUSTER:-tenir-acceptance}"
export TENIR_SUITE_CONTEXT="kind-${TENIR_SUITE_CLUSTER}"
logs="${TENIR_ACCEPTANCE_LOGS:-${TENIR_SUITE_WORK}/logs-${version}}"
release="${TENIR_SUITE_WORK}/release"
images="${TENIR_SUITE_WORK}/images"
mkdir -p "${logs}"
cd "${root}"

# The commit the suite is built from: the release's tag, or the candidate's.
head="$(git rev-parse HEAD)"
if [[ -n "${candidate}" ]]; then
  read -r sha workflow event conclusion < <(gh run view "${candidate}" --repo "${repository}" \
    --json headSha,workflowName,event,conclusion -q '"\(.headSha) \(.workflowName) \(.event) \(.conclusion)"') || true
  [[ "${workflow:-} ${event:-}" == "release workflow_dispatch" ]] \
    || stop "run ${candidate} is no manual run of the release workflow"
  [[ "${conclusion:-}" == success ]] || stop "run ${candidate} ended with ${conclusion:-no conclusion}"
  [[ "${sha:-}" == "${head}" ]] || stop "check out ${sha:-its commit} first: the suite is built from the candidate's commit"
  crate="$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)"
  [[ "${crate}" == "${version}" ]] || stop "the candidate's commit is version ${crate}, not ${version}"
  echo "the candidate: run ${candidate} of the release workflow, on ${sha}"
else
  [[ "${head}" == "$(git rev-parse "${tag}^{commit}")" ]] \
    || stop "check out ${tag} first: the suite is built from the release's tag"
fi

# The suite runs the keeper in its own process, so it is built with
# optimisations: the suite profile, in the workspace's Cargo.toml.
tenir_suite="${TENIR_SUITE_BIN:-}"
if [[ -z "${tenir_suite}" ]]; then
  cargo build --quiet --locked --profile suite -p tenir-suite
  tenir_suite="$(cargo metadata --format-version 1 --no-deps --quiet | jq -r .target_directory)/suite/tenir-suite"
fi
export TENIR_SUITE_BIN="${tenir_suite}"

# The groups this run takes, each with its cluster's nodes.
groups=()
while read -r name nodes; do
  if ((${#only[@]} > 0)); then
    for one in "${only[@]}"; do
      if [[ "${one}" == "${name}" || ("${one}" == cluster && "${nodes}" != 0) ]]; then groups+=("${name}"); fi
    done
  elif [[ -z "${except}" || "${nodes}" == 0 ]]; then
    groups+=("${name}")
  fi
done < <("${tenir_suite}" --acceptance groups)
((${#groups[@]} > 0)) || stop "no group of suite/acceptance/groups.yaml is named: ${only[*]}"

export TENIR_ACCEPTANCE_VERSION="${version}" TENIR_ACCEPTANCE_COMMIT="${head}" TENIR_ACCEPTANCE_CANDIDATE="${candidate}"
export TENIR_ACCEPTANCE_RELEASE="${release}" TENIR_ACCEPTANCE_LAYOUTS="${images}"
export TENIR_ONBOARD_LOGS="${logs}/onboard"
TENIR_ACCEPTANCE_MACHINE="${TENIR_ACCEPTANCE_MACHINE:-$("${suite}/acceptance/machine.sh" "this machine")}"
export TENIR_ACCEPTANCE_MACHINE

# The release's files, or the candidate's: its archives, SHA256SUMS and the
# digest of its image. The gate's proofs need none of them.
if [[ "${groups[*]}" != gate ]]; then
  rm -rf "${release}" "${images}"
  mkdir -p "${release}"
  os="$(uname -s | tr '[:upper:]' '[:lower:]')"
  arch="$(uname -m)"
  case "${arch}" in x86_64) arch=amd64 ;; aarch64) arch=arm64 ;; esac
  asset="tenir-${version}-${os}-${arch}.tar.gz"
  if [[ -n "${candidate}" ]]; then
    gh run download "${candidate}" --repo "${repository}" -n candidate -D "${release}"
    gh run download "${candidate}" --repo "${repository}" -n image -D "${images}"
    named="$(sed -n 's/.*@\(sha256:[0-9a-f]\{64\}\)$/\1/p' "${images}/tenir-${version}/REFERENCE")"
  else
    (cd "${release}" && gh release download "${tag}" --repo "${repository}" --pattern "${asset}" --pattern SHA256SUMS)
    named="$(gh release view "${tag}" --repo "${repository}" --json body -q .body | grep -o 'sha256:[0-9a-f]\{64\}' | head -1)"
  fi
  [[ -n "${named}" ]] || stop "no digest is named for the release's image"
  (
    cd "${release}"
    grep " ${asset}\$" SHA256SUMS | shasum -a 256 -c -
    mkdir cli
    tar -xzf "${asset}" -C cli
  )
  export TENIR_SUITE_TENIR="${release}/cli/tenir"
  [[ "$("${TENIR_SUITE_TENIR}" --version)" == "tenir ${version}" ]] \
    || stop "the release's CLI says it is $("${TENIR_SUITE_TENIR}" --version), not tenir ${version}"
  export TENIR_ACCEPTANCE_DIGEST="${named}"
  export TENIR_SUITE_IMAGE="localhost:${KIND_REGISTRY_PORT:-5001}/tenir/tenir@${named}"
  echo "the release's CLI: ${asset}, and its image: ${named}"
fi

status=0
for name in "${groups[@]}"; do
  code=0
  "${tenir_suite}" --acceptance group "${name}" "${logs}" || code=$?
  # A failure is the news, whatever did not run beside it.
  if ((code == 1 || code == 2 || status == 0)); then status="${code}"; fi
  # The next group starts on a cluster of its own. GitHub's machine goes
  # with its one group.
  if [[ -z "${GITHUB_ACTIONS:-}" && -s "${TENIR_SUITE_WORK}/kubeconfig" ]]; then
    "${suite}/cluster/down.sh" || true
    rm -f "${TENIR_SUITE_WORK}/kubeconfig"
  fi
done
echo "the logs: ${logs}"
if [[ -z "${table}" ]]; then exit "${status}"; fi

if [[ -n "${github}" ]]; then
  rm -rf "${logs}/github"
  mkdir -p "${logs}/github"
  "${suite}/acceptance/github.sh" "${github}" "${logs}/github"
fi
code=0
TENIR_ACCEPTANCE_TABLE="${logs}/table.md" "${tenir_suite}" --acceptance table "${logs}" || code=$?
exit "${code}"
