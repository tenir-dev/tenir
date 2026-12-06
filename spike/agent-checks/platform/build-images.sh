#!/usr/bin/env bash
# Builds, on the runner, what the checks run: the sample agent and its slow
# variant, the toolbox (with kubectl-ate and, when built, the Rust client of
# C9), and, for the AX checks, AX's CLI. Pushes them to the kind registry and
# writes their references, by digest, to images.env.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
spike="$(cd "${here}/.." && pwd)"
root="$(cd "${spike}/../.." && pwd)"
work="${TENIR_SUITE_WORK:-${root}/suite/.tmp}"
out="${SPIKE_OUT:-${spike}/out}"
reg="localhost:${KIND_REGISTRY_PORT:-5001}"
release="$(sed -n 's/^  release: //p' "${root}/packs/agent-substrate/pack.yaml" | head -n 1)"
substrate="${work}/substrate-${release}"
mkdir -p "${out}"

digest_of() { # repo tag -> sha256:...
  curl -fsSI -H 'Accept: application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json' \
    "http://localhost:${KIND_REGISTRY_PORT:-5001}/v2/$1/manifests/$2" | tr -d '\r' | awk 'tolower($1) == "docker-content-digest:" { print $2 }'
}
push() { # name -> reference by digest
  docker push --quiet "${reg}/spike/$1:spike" >/dev/null
  echo "${reg}/spike/$1@$(digest_of "spike/$1" spike)"
}

echo "== the sample agent"
docker build --quiet -t "${reg}/spike/sample:spike" "${spike}/images/sample" >/dev/null
SAMPLE="$(push sample)"
docker build --quiet --build-arg "BASE=${SAMPLE}" -f "${spike}/images/sample/Dockerfile.slow" \
  -t "${reg}/spike/sample-slow:spike" "${spike}/images/sample" >/dev/null
SAMPLE_SLOW="$(push sample-slow)"
echo "== the sample's start on the runner itself, outside any sandbox"
for i in 1 2 3; do
  TIMEFORMAT="docker run, python3 with the sample's imports: %R s wall"
  time docker run --rm --entrypoint python3 "${SAMPLE}" \
    -c "import time; t=time.time(); import hashlib, json, os, signal, ssl, threading, urllib.request, urllib.error, http.server; print('imports took', round(time.time()-t, 3), 's')" 2>&1
done
echo "sample ${SAMPLE}"
echo "sample-slow ${SAMPLE_SLOW}"
docker image inspect --format 'base python image: {{.Id}} {{.Size}} bytes' "${reg}/spike/sample:spike"

echo "== kubectl-ate from Agent Substrate ${release}"
ctx="${work}/toolbox-ctx"
rm -rf "${ctx}"
mkdir -p "${ctx}"
cp -R "${spike}/images/toolbox/." "${ctx}/"
(cd "${substrate}" && GOTOOLCHAIN=auto CGO_ENABLED=0 go build -mod=vendor -o "${ctx}/bin/kubectl-ate" ./cmd/kubectl-ate)
"${ctx}/bin/kubectl-ate" --version || true
if [[ -x "${spike}/c9-client/target/release/c9-client" ]]; then
  cp "${spike}/c9-client/target/release/c9-client" "${ctx}/bin/c9-client"
fi
if [[ -n "${AX_CLI_SOURCE:-}" && -d "${AX_CLI_SOURCE}" ]]; then
  echo "== ax CLI from ${AX_CLI_SOURCE}"
  (cd "${AX_CLI_SOURCE}" && GOTOOLCHAIN=auto CGO_ENABLED=0 go build -o "${ctx}/bin/ax" ./cmd/ax)
fi
if [[ -x "${spike}/door/stub/stub" ]]; then
  cp "${spike}/door/stub/stub" "${ctx}/bin/door-stub"
fi

echo "== the toolbox"
docker build --quiet -t "${reg}/spike/toolbox:spike" "${ctx}" >/dev/null
TOOLBOX="$(push toolbox)"
echo "toolbox ${TOOLBOX}"

{
  echo "SAMPLE=${SAMPLE}"
  echo "SAMPLE_SLOW=${SAMPLE_SLOW}"
  echo "TOOLBOX=${TOOLBOX}"
} >"${out}/images.env"
cat "${out}/images.env"
