#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# The keeper that ships, building through the real gate. On a fresh kind
# cluster it applies what `tenir install` prints, unfiltered, so the keeper
# runs as its own Deployment in the cluster. The record is on GitHub, behind
# the gate's ruleset and the tenir-verify app. From there the script takes
# only people's steps, as one person who is ops in the charter and the one
# member of the team growth:
#   - the charter's change: the team, its share and the cluster's registry;
#   - the declaration of the sample agent echo, and its acceptance;
#   - an approval as ops of each of Tenir's changes to the platform that
#     waits for ops, a change whose files are all under platform/<cluster>/
#     or changelog/<cluster>/.
# It approves no other change, and says so when one waits for ops. The keeper
# builds the platform and keeps echo. The script stops once `tenir status`
# says that echo is kept, and exits 1 if it is not kept within two hours.
#
# Before it changes anything, it stops if the record holds branches that an
# earlier build left and that this one would name again: charter/build,
# declare/growth/echo, or the keeper's tenir/... branches. Rename them aside
# first, or use a record repository made new.
#
#   suite/gate/build.sh [stage]   every stage, or one of: cluster, images,
#                                 record, install, declare, keep, evidence;
#                                 `rest` runs record onward, `down` deletes
#                                 the cluster, its registry and its network
#
# The gate reads each placed image from the charter's registry, here
# localhost:<KIND_REGISTRY_PORT> on this machine, and GitHub's own runners
# cannot reach it: they fail echo's placement closed. So the record's gate
# job runs on a self-hosted runner on this machine, with --network host on
# the gate's `docker run`, so that its container reaches the registry. Keep
# that runner's Docker and git off the macOS keychain (DOCKER_CONFIG with an
# entry of its own, GIT_CONFIG_NOSYSTEM=1), or its first sign-in waits there.
#
# Run it from a checkout of the release it builds with: it takes echo, the
# packs' images, the registry patch and the image loader from the checkout.
# It needs docker, kind, kubectl, crane, gh and python3, and in the
# environment:
#   TENIR_BUILD_REPOSITORY  the record repository, owner/name, as `tenir init`
#                           left it, with the gate of docs/guides/gate-setup.md
#                           and both apps installed; use one for this alone
#   TENIR_BUILD_TENIR       the release's tenir binary
#   TENIR_BUILD_IMAGES      the release's pack-export folder, with Tenir's own
#                           image, as suite/cluster/load-images.sh reads it
#   TENIR_BUILD_PERSON      the person's GitHub login, ops in the charter
#   TENIR_GITHUB_TOKEN      the person's token; gh acts with it too
#   TENIR_BUILD_APP_ID, TENIR_BUILD_INSTALLATION, TENIR_BUILD_KEY_FILE
#                           the tenir app, for the keeper's and Argo CD's
#                           Secrets; the key is read from its file, never
#                           printed
#   TENIR_BUILD_VERIFY_APP_ID  the tenir-verify app, whose check alone counts
# and optionally:
#   TENIR_BUILD_CLUSTER     the charter's cluster [lab]
#   TENIR_BUILD_WORK        its files, the kubeconfig among them [suite/.tmp/build]
#   KIND_EXPERIMENTAL_DOCKER_NETWORK, KIND_REGISTRY_PORT
#                           the cluster's own network and registry port, beside
#                           other kind clusters on one Docker [tenir-build, 5004]
#   TENIR_BUILD_KEEPER_PORT the local port of the keeper's port-forward [18090]
set -uo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
: "${TENIR_BUILD_REPOSITORY:?} ${TENIR_BUILD_TENIR:?} ${TENIR_BUILD_IMAGES:?} ${TENIR_BUILD_PERSON:?} ${TENIR_GITHUB_TOKEN:?}"
: "${TENIR_BUILD_APP_ID:?} ${TENIR_BUILD_INSTALLATION:?} ${TENIR_BUILD_KEY_FILE:?} ${TENIR_BUILD_VERIFY_APP_ID:?}"
R=$TENIR_BUILD_REPOSITORY
T=$TENIR_BUILD_TENIR
ME=$TENIR_BUILD_PERSON
VERIFY=$TENIR_BUILD_VERIFY_APP_ID
CLUSTER=${TENIR_BUILD_CLUSTER:-lab}
CTX=kind-$CLUSTER
W=${TENIR_BUILD_WORK:-$root/suite/.tmp/build}
export KIND_EXPERIMENTAL_DOCKER_NETWORK=${KIND_EXPERIMENTAL_DOCKER_NETWORK:-tenir-build}
export KIND_REGISTRY_PORT=${KIND_REGISTRY_PORT:-5004}
NET=$KIND_EXPERIMENTAL_DOCKER_NETWORK
PORT=$KIND_REGISTRY_PORT
REG=localhost:$PORT/build
FWD=${TENIR_BUILD_KEEPER_PORT:-18090}
KP=http://127.0.0.1:$FWD
export GH_TOKEN=$TENIR_GITHUB_TOKEN KUBECONFIG=$W/kubeconfig
mkdir -p "$W"
version=$("$T" --version | awk '{print $2}')
say() { echo "[$(date -u +%H:%M:%SZ)] $*"; }
fail() { say "STOP: $*"; exit 1; }
k() { kubectl --context "$CTX" "$@"; }
email() { echo "$(gh api "users/$ME" -q .id)+$ME@users.noreply.github.com"; }
check() { # the tenir-verify app's last completed check on a commit: conclusion, then summary
  gh api "repos/$R/commits/$1/check-runs?check_name=tenir/verify" \
    -q "[.check_runs[] | select(.app.id == $VERIFY and .status == \"completed\")] | last | (.conclusion // \"\") + \" \" + (.output.summary // \"\")"
}

# The branches that this script, tenir declare and the keeper name. An
# earlier build may have left them on the record, and naming one again stops
# the build halfway, at GitHub's "Reference already exists": say so first.
earlier() {
  local names left
  names=$(gh api "repos/$R/branches?per_page=100" --paginate -q '.[].name') || fail "listing the record's branches"
  left=$(grep -E '^(charter/build|declare/growth/echo|tenir/.+)$' <<< "$names" || true)
  [ -z "$left" ] || fail "the record holds branches of an earlier build, which this one names again: $(paste -sd ' ' - <<< "$left"). Rename them aside first, or use a record repository made new"
  say "the record holds no branch of an earlier build"
}

cluster() {
  local release; release=$(sed -n 's/^  release: //p' "$root/packs/agent-substrate/pack.yaml" | head -n 1)
  say "the cluster $CLUSTER: Agent Substrate $release's script, on the network $NET, its registry on port $PORT"
  rm -rf "$W/substrate"
  git clone -q --depth 1 --branch "$release" https://github.com/agent-substrate/substrate.git "$W/substrate" 2>/dev/null || fail "cloning Agent Substrate"
  git -C "$W/substrate" apply "$root/suite/cluster/substrate-registry.patch" || fail "applying the registry patch"
  (cd "$W/substrate" && KIND_CLUSTER_NAME=$CLUSTER hack/create-kind-cluster.sh) || fail "creating the cluster"
  k wait --for=condition=Ready node --all --timeout=5m > /dev/null || fail "the node is not ready"
  k get nodes -o wide
}

images() {
  say "the packs' images and Tenir's own, from $TENIR_BUILD_IMAGES, into $REG"
  bash "$root/suite/cluster/load-images.sh" "$TENIR_BUILD_IMAGES" "$REG" | tee "$W/images.txt" || fail "loading the images"
  # The quickstart's step 7: every other image the packs pin, copied by crane
  # under the same digest, since the charter's registry is where the platform
  # pulls from.
  local image name
  while read -r image; do
    name=${image%%@*}
    awk -v n="$name" '$1 == n {found = 1} END {exit !found}' "$W/images.txt" && continue
    crane copy "$image" "$REG/${name##*/}@${image#*@}" > /dev/null 2> "$W/crane.err" || { tail -3 "$W/crane.err"; fail "copying $name"; }
    echo "copied $name"
    # Not those of the packs that only models need: this platform has none, and a
    # model server's image is 18 GB for its two architectures.
  done < <(find "$root/packs" -name pack.yaml ! -path '*/cert-manager/*' ! -path '*/kserve/*' ! -path '*/model-door/*' ! -path '*/prometheus/*' -exec sed -n '/^images:/,/^[^ #]/s/^  [A-Za-z]*: //p' {} \; | sort -u)
}

record() {
  say "preflight, then the charter: team growth, its share, the cluster's registry"
  k wait --for=condition=Ready node --all --timeout=5m > /dev/null || fail "the node is not ready"
  "$T" preflight --context "$CTX" --registry "$REG" | tee "$W/preflight.txt"
  "$T" preflight --context "$CTX" --registry "$REG" --json > "$W/preflight.json" || fail "preflight: a requirement is not met"
  rm -rf "$W/record"
  git clone -q "https://x-access-token:$TENIR_GITHUB_TOKEN@github.com/$R.git" "$W/record" || fail "cloning the record"
  "$root/suite/cluster/s3.sh" up "$NET" "$W" || fail "the S3 store for snapshots"
  python3 -I - "$W/record/charter/$CLUSTER.yaml" "$REG" "$ME" <<'EOF' || fail "editing the charter: is it as tenir init wrote it?"
import re, sys
p, reg, me = sys.argv[1:4]
t = open(p).read()
t = re.sub(r"(?m)^  teams: \{\}$", "  teams:\n    growth: [" + me + "]", t, count=1)
t = re.sub(r"(?m)^  draft: \{[^}]*\}$",
           '  growth: { cpu: "1", memory: 1Gi, atOnce: 1 }\n  draft: { cpu: 500m, memory: 512Mi, atOnce: 1, expiresAfter: 72h }', t, count=1)
t = re.sub(r"(?m)^mustReuse: \{\}$", "mustReuse: { registry: " + reg + " }", t, count=1)
t = re.sub(r"(?m)^# snapshotStorage: .*$",
           'snapshotStorage: { endpoint: "http://tenir-any-s3:9000", bucket: tenir-suite-snapshots, region: us-east-1 }', t, count=1)
assert "growth: [" + me + "]" in t and "growth: { cpu" in t and "registry: " + reg in t and "\nsnapshotStorage:" in t
open(p, "w").write(t)
EOF
  local g="git -C $W/record" pr c
  $g checkout -q -b charter/build
  $g -c user.name="$ME" -c user.email="$(email)" commit -q -am "The charter of $CLUSTER: team growth and the cluster's registry"
  $g push -q origin charter/build 2>&1 | { grep -v '^remote:' || true; }
  pr=$(gh pr create --repo "$R" --base main --head charter/build --title "The charter: team growth and the cluster's registry" \
    --body "Ops' change of the charter, for the keeper that ships (suite/gate/build.sh)." | grep -m1 -o '[0-9]*$') || fail "opening the charter's pull request"
  say "the charter's pull request #$pr; waiting for tenir/verify"
  for _ in $(seq 1 40); do c=$(check "$($g rev-parse HEAD)"); [ -n "${c// /}" ] && break; sleep 15; done
  say "tenir/verify on #$pr: ${c:-none}"
  [ "${c%% *}" = success ] || fail "the gate did not pass the charter's change"
  gh pr merge "$pr" --repo "$R" --squash --author-email "$(email)" --delete-branch > /dev/null 2>&1 || true
  [ "$(gh pr view "$pr" --repo "$R" --json state -q .state)" = MERGED ] || fail "merging the charter's change"
  say "merged #$pr"
}

install_tenir() {
  local digest; digest=$(awk -v v="/tenir:$version" 'substr($1, length($1) - length(v) + 1) == v {print $2}' "$W/images.txt" | head -1)
  [ -n "$digest" ] || fail "no digest for Tenir's image $version in $W/images.txt"
  say "tenir install, as it prints, with Tenir's image by digest: $REG/tenir@$digest"
  "$T" install --cluster "$CLUSTER" --repository "https://github.com/$R.git" \
    --registry-endpoint "localhost:$PORT=http://kind-registry:5000" --image "$REG/tenir@$digest" > "$W/install.yaml" || fail "tenir install"
  k apply --server-side --force-conflicts -f "$W/install.yaml" > "$W/apply-1.txt" 2>&1
  k wait --for=condition=Established --timeout=2m crd/applications.argoproj.io crd/appprojects.argoproj.io || fail "Argo CD's definitions"
  k apply --server-side --force-conflicts -f "$W/install.yaml" > "$W/apply-2.txt" 2>&1 || { tail -5 "$W/apply-2.txt"; fail "the second apply"; }
  say "the Secrets, from the tenir app's key file"
  k -n tenir-system delete secret tenir-github-app --ignore-not-found > /dev/null
  k -n tenir-system create secret generic tenir-github-app --from-literal=app-id="$TENIR_BUILD_APP_ID" \
    --from-literal=installation-id="$TENIR_BUILD_INSTALLATION" --from-file=private-key.pem="$TENIR_BUILD_KEY_FILE" \
    --from-literal=verify-app-id="$VERIFY" > /dev/null || fail "the tenir-github-app Secret"
  k create namespace ate-system --dry-run=client -o yaml | k apply -f - > /dev/null
  k -n ate-system create secret generic ate-snapshot-store-keys --from-env-file="$W/snapshot-keys" \
    --dry-run=client -o yaml | k apply -f - > /dev/null || fail "the snapshot bucket's keys Secret"
  k -n argocd delete secret tenir-record-repository --ignore-not-found > /dev/null
  k -n argocd create secret generic tenir-record-repository --from-literal=type=git \
    --from-literal=url="https://github.com/$R.git" --from-literal=githubAppID="$TENIR_BUILD_APP_ID" \
    --from-literal=githubAppInstallationID="$TENIR_BUILD_INSTALLATION" --from-file=githubAppPrivateKey="$TENIR_BUILD_KEY_FILE" > /dev/null || fail "Argo CD's Secret"
  k -n argocd label secret tenir-record-repository argocd.argoproj.io/secret-type=repository > /dev/null
  k -n tenir-system create secret generic tenir-registry-push --type=kubernetes.io/dockerconfigjson \
    --from-literal=.dockerconfigjson='{"auths":{}}' > /dev/null 2>&1 || true
  k -n tenir-system rollout restart deployment/tenir-keeper > /dev/null
  k -n tenir-system rollout status deployment/tenir-keeper --timeout=5m || { k -n tenir-system describe pod -l app.kubernetes.io/name=tenir-keeper | tail -20; fail "the keeper does not start"; }
  say "the keeper runs inside the cluster"
}

declare_echo() {
  say "the sample agent echo, built and pushed to $REG"
  # Built with the time in a label, so that each run's echo has a digest of
  # its own: the keeper names the proof's branch after the wrapped image, and
  # takes a pull request merged from that branch as the proof done, which a
  # record used before may hold.
  docker build -q --label "dev.tenir.suite.built=$(date -u +%Y-%m-%dT%H:%M:%SZ)" -t "$REG/echo:1.0" \
    "$root/fixtures/agents/echo" > /dev/null || fail "building echo"
  docker push -q "$REG/echo:1.0" > /dev/null || fail "pushing echo"
  "$T" declare "$REG/echo:1.0" --team growth --as "$ME" --repo "$R" | tee "$W/declare.txt" || fail "tenir declare"
  # The declaration's own number, since a record used before has merged ones
  # from the same branch.
  sed -n 's/.* is pull request #\([0-9]*\).*/\1/p' "$W/declare.txt" | head -n 1 > "$W/declaration"
  [ -s "$W/declaration" ] || fail "tenir declare named no pull request"
}

forward() {
  pgrep -f "context $CTX -n tenir-system port-forward deploy/tenir-keeper $FWD:8080" > /dev/null && return
  (k -n tenir-system port-forward deploy/tenir-keeper "$FWD:8080" > "$W/forward.log" 2>&1 &)
  sleep 3
}

keep() {
  say "accepting echo, and approving as ops Tenir's changes to the platform that wait for ops, until echo is kept"
  local declared=open i pr head verdict others card
  : > "$W/not-platform.txt"
  for i in $(seq 1 240); do
    forward
    if [ "$declared" = open ]; then
      "$T" accept growth/echo --verify-app "$VERIFY" --as "$ME" --repo "$R" 2>&1 | tail -2 | sed 's/^/  accept: /'
      [ "$(gh pr view "$(cat "$W/declaration")" --repo "$R" --json state -q .state)" = MERGED ] \
        && { declared=merged; say "the declaration #$(cat "$W/declaration") is merged"; }
    fi
    for pr in $(gh pr list --repo "$R" --state open --json number,author -q '.[] | select(.author.is_bot) | .number'); do
      head=$(gh api "repos/$R/pulls/$pr" -q .head.sha)
      verdict=$(check "$head")
      case "$verdict" in
        failure*"approval from ops"*)
          others=$(gh api "repos/$R/pulls/$pr/files" -q '.[].filename' | grep -v -E "^(platform|changelog)/$CLUSTER/" || true)
          if [ -n "$others" ]; then
            grep -qx "$pr" "$W/not-platform.txt" || { echo "$pr" >> "$W/not-platform.txt"
              say "not approved: #$pr waits for ops and is not a change to the platform: $(tr "\n" " " <<< "$others")"; }
          elif [ -z "$(gh api "repos/$R/pulls/$pr/reviews" -q "[.[] | select(.user.login == \"$ME\" and .commit_id == \"$head\" and .state == \"APPROVED\")] | .[0].id // empty")" ]; then
            gh api -X POST "repos/$R/pulls/$pr/reviews" -f event=APPROVE -f commit_id="$head" --silent \
              && gh workflow run tenir-verify.yml --repo "$R" -f pr="$pr" > /dev/null \
              && say "approved #$pr as ops: $(gh pr view "$pr" --repo "$R" --json title -q .title)"
          fi ;;
      esac
    done
    card=$("$T" status growth/echo --keeper "$KP" 2>&1)
    [ $((i % 6)) -eq 1 ] && echo "$card" | head -4 | sed 's/^/  status: /'
    if echo "$card" | grep -q '^growth/echo is kept'; then say "echo is kept"; printf "%s\n" "$card" | sed "s/^/  /"; return 0; fi
    sleep 30
  done
  fail "echo is not kept after two hours"
}

evidence() {
  say "the evidence"
  forward
  "$T" status --keeper "$KP" 2>&1 | sed 's/^/  /'
  "$T" status growth/echo --keeper "$KP" 2>&1 | sed 's/^/  /'
  "$T" runs growth/echo --keeper "$KP" 2>&1 | sed 's/^/  /'
  echo "  merged pull requests on $R:"
  gh pr list --repo "$R" --state merged --limit 60 --json number,title,author -q '.[] | "    #\(.number) \(.author.login): \(.title)"'
  k get pods -A -o wide 2>&1 | sed 's/^/  /'
  echo "  the keeper runs $(k -n tenir-system get deployment tenir-keeper -o jsonpath='{.spec.template.spec.containers[0].image}')"
}

down() {
  pkill -f "context $CTX -n tenir-system port-forward deploy/tenir-keeper $FWD:8080" || true
  kind delete cluster --name "$CLUSTER"
  "$root/suite/cluster/s3.sh" down "$W"
  docker rm -f "$NET-registry" > /dev/null 2>&1 || true
  docker network rm "$NET" > /dev/null 2>&1 || true
}

case "${1:-all}" in
  all) earlier; cluster; images; record; install_tenir; declare_echo; keep; evidence ;;
  rest) earlier; record; install_tenir; declare_echo; keep; evidence ;;
  record) earlier; record ;;
  install) install_tenir ;;
  declare) declare_echo ;;
  cluster|images|keep|evidence|down) "$1" ;;
  *) echo "unknown stage: $1" >&2; exit 2 ;;
esac
say "build.sh ended"
