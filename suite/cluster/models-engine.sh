#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Builds what answers in the model server's place in the scenarios of models,
# llm-d's inference simulator (suite/cluster/models-engine), and pushes it to
# the kind registry under the name and tag that the kserve pack gives the
# server's image. The suite then puts its digest where the pack pins the
# server's (suite/src/packs.rs, `simulated_engine`). Prints the image's
# reference, pinned by digest. Stops when the pack pins another server than the
# one the simulator answers for.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "${here}/../.." && pwd)"
server="$(sed -n 's/^  server: \(.*\)@sha256:[0-9a-f]\{64\}$/\1/p' "${root}/packs/kserve/pack.yaml")"
if [[ -z "${server}" ]]; then
  echo "packs/kserve/pack.yaml pins no image named server" >&2
  exit 1
fi
known="$(sed -n 's/^server=//p' "${here}/models-engine/vllm")"
if [[ "${server}" != "${known}" ]]; then
  echo "packs/kserve/pack.yaml pins ${server}, and suite/cluster/models-engine/vllm answers for ${known:-no server}: put the new one there, with the version of vLLM in it, and look at the arguments it takes" >&2
  exit 1
fi
image="localhost:${KIND_REGISTRY_PORT:-5001}/tenir/${server##*/}"
docker build --quiet -t "${image}" "${here}/models-engine" >&2
docker push --quiet "${image}" >&2
echo "${image%:*}@$(crane digest "${image}")"
