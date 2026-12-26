#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# The gate's proof on GitHub: every case of fixtures/gate/ as a pull request on
# a record repository where GitHub enforces the gate (its ruleset and its
# tenir-verify environment), each judged by the gate's own workflow and the
# tenir-verify app, then the ways around it. It prints one line per case and
# per way around, and exits 1 if any differs from what is expected.
#
# A case passes when its check passes or fails as `passes` says, each
# change is judged as `expect` says, and the gate's words hold each of its
# `errors`. A head whose platform file does not read names no release to
# judge with, so the gate's workflow refuses it before `tenir verify`, with
# the record's error and no report of its changes: a case that expects that
# refusal and those errors passes so. The gate on GitHub also reads from the
# registry each image that the head places, which the cases' tests do not:
# their images are made up, so it fails such a case closed. A case expected
# to pass that fails for that alone, with each change judged as expected, is
# CLOSED, not FAIL.
#
#   suite/gate/run.sh [case ...]     every case and the ways around, or the
#                                    cases named and no way around
#
# It needs, in the environment:
#   TENIR_GATE_REPOSITORY  the record repository, owner/name; its main is
#                          replaced once per case, so use one for this alone
#   TENIR_GATE_RELEASE     the release whose workflow and image judge
#   TENIR_GATE_PEOPLE      two GitHub logins, the people a case's logins map to
#   TENIR_GATE_TOKENS      each one's token, in the same order, space-separated;
#                          the first must be able to write workflows (a token
#                          with the `workflow` scope): main's tree holds the
#                          gate's workflow, and forged-workflow adds one
#   TENIR_GATE_BOT         the tenir app's bot login, such as tenir-acme[bot]
#   TENIR_GATE_APP_ID, TENIR_GATE_INSTALLATION, TENIR_GATE_KEY_FILE
#                          the tenir app, to act as Tenir's identity
#   TENIR_GATE_VERIFY_APP_ID  the tenir-verify app, whose check alone counts
# and optionally:
#   TENIR_GATE_FORK        one person's fork of the repository, owner/name, for
#                          the case whose pushers are not known, which its
#                          owner opens; without it, that case is skipped
#   TENIR_GATE_RUNS_ON     the labels of the runner that the gate's job runs
#                          on, such as [self-hosted, tenir-proof], in place of
#                          GitHub's runners: for a Tenir image built on this
#                          machine, for its architecture alone
# The repository has the ruleset `tenir-gate` of docs/guides/gate-setup.md, and
# gh is signed in as an administrator of it, to lift the ruleset for the push
# that lays each case's base on main.
#
# A case that needs a third person is skipped. The gate judges at the real
# time, not at a case's `now`. Main is put back as it was at the start.
set -uo pipefail
here=$(cd "$(dirname "$0")/../.." && pwd)
: "${TENIR_GATE_REPOSITORY:?} ${TENIR_GATE_RELEASE:?} ${TENIR_GATE_PEOPLE:?} ${TENIR_GATE_TOKENS:?}"
: "${TENIR_GATE_BOT:?} ${TENIR_GATE_APP_ID:?} ${TENIR_GATE_INSTALLATION:?} ${TENIR_GATE_KEY_FILE:?} ${TENIR_GATE_VERIFY_APP_ID:?}"
R=$TENIR_GATE_REPOSITORY
FORK=${TENIR_GATE_FORK:-}
read -r -a people <<< "$TENIR_GATE_PEOPLE"
read -r -a tokens <<< "$TENIR_GATE_TOKENS"
[ ${#people[@]} -eq 2 ] && [ ${#tokens[@]} -eq 2 ] || { echo "two people and two tokens"; exit 2; }
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
failed=0

# Tenir's identity: a token of the tenir app's installation, kept for half an
# hour (it lasts an hour).
b64url() { openssl base64 -A | tr '+/' '-_' | tr -d '='; }
bot_token() {
  local now h p s kept=$work/bot-token
  now=$(date +%s)
  if [ -s "$kept" ] && [ $((now - $(stat -f %m "$kept" 2>/dev/null || stat -c %Y "$kept"))) -lt 1800 ]; then
    cat "$kept"; return
  fi
  h=$(printf '{"alg":"RS256","typ":"JWT"}' | b64url)
  p=$(printf '{"iat":%d,"exp":%d,"iss":"%s"}' $((now - 60)) $((now + 540)) "$TENIR_GATE_APP_ID" | b64url)
  s=$(printf '%s.%s' "$h" "$p" | openssl dgst -sha256 -sign "$TENIR_GATE_KEY_FILE" | b64url)
  curl -sf -X POST -H "Authorization: Bearer $h.$p.$s" -H "Accept: application/vnd.github+json" \
    "https://api.github.com/app/installations/$TENIR_GATE_INSTALLATION/access_tokens" | jq -r .token > "$kept"
  cat "$kept"
}

# The token that acts as `who`: one of the two people, or the bot.
token_of() {
  case "$1" in
    "${people[0]}") echo "${tokens[0]}" ;;
    "${people[1]}") echo "${tokens[1]}" ;;
    "$TENIR_GATE_BOT") bot_token ;;
    *) echo "no token for $1" >&2; return 1 ;;
  esac
}
# gh, without the hint it prints about waiting on a pull request's events.
gh() {
  local err code
  err=$(mktemp "$work/err.XXXX")
  command gh "$@" 2> "$err"; code=$?
  sed '/^hint: if you need to wait for this pull request/,/may not be enabled for your account\.$/d' "$err" >&2
  rm -f "$err"; return $code
}
# gh as `who`.
as() { local who=$1; shift; GH_TOKEN=$(token_of "$who") gh "$@"; }

# Pushes from the clone at $1 as $2 to the repository $3: the rest is git
# push's. Only git's own errors are printed, with no token in them. A push
# that GitHub fails with a server error is tried again, twice at most; a
# refusal is not.
pushes() {
  local dir=$1 who=$2 repo=$3 out code try; shift 3
  for try in 1 2 3; do
    out=$(git -C "$dir" push -q "https://x-access-token:$(token_of "$who")@github.com/$repo.git" "$@" 2>&1)
    code=$?
    [ $code -eq 0 ] && return 0
    grep -qE 'Internal Server Error|The requested URL returned error: 5|remote end hung up|RPC failed' <<< "$out" || break
    [ $try -lt 3 ] && { echo "  GitHub failed a push by $who (try $try), trying again" >&2; sleep 10; }
  done
  sed -E 's/x-access-token:[^@]*@/x-access-token:***@/g; /^remote: *$/d; s/^/  /' <<< "$out" >&2
  return $code
}

# The case's logins, in the order they first appear: author, pushers, approvers.
case_logins() {
  python3 -I - "$1" <<'EOF'
import re, sys
seen = []
for line in open(sys.argv[1]):
    m = re.match(r'^(author|pushed|approvals):\s*(.*)$', line)
    if not m:
        continue
    v = m.group(2).strip()
    items = [x.strip().strip('"\'') for x in v[1:-1].split(',')] if v.startswith('[') else [v.strip('"\'')]
    for x in items:
        if x and x not in seen:
            seen.append(x)
print(" ".join(seen))
EOF
}
field() { sed -n "s/^$2: *//p" "$1" | head -1 | tr -d '"'; }
# A list of paths, one a line, written [a, b] or as lines of `  - a`.
paths() {
  python3 -I - "$1" "$2" <<'EOF'
import re, sys
lines = open(sys.argv[1]).read().splitlines()
for i, line in enumerate(lines):
    m = re.match(r'^' + re.escape(sys.argv[2]) + r':\s*(.*?)\s*$', line)
    if not m:
        continue
    v = m.group(1)
    if v.startswith('['):
        items = v.strip('[]').split(',')
    elif v:
        items = [v]
    else:
        items = []
        for next_line in lines[i + 1:]:
            item = re.match(r'^\s+-\s+(.*?)\s*$', next_line)
            if not item:
                break
            items.append(item.group(1))
    for item in items:
        item = item.strip().strip('"\'')
        if item:
            print(item)
    break
EOF
}
# A list of logins: only the list's own brackets go, not a bot's [bot].
list() { field "$1" "$2" | sed 's/^\[//; s/\]$//' | tr ',' ' '; }

# Replaces each login of the map in every text file of a tree, as a whole word,
# and gives the tree the gate's workflow of the release that judges.
rewrite() {
  local tree=$1; shift
  python3 -I - "$tree" "$@" <<'EOF'
import os, re, sys
tree, pairs = sys.argv[1], sys.argv[2:]
subs = [(re.compile(r'(?<![\w-])' + re.escape(pairs[i]) + r'(?![\w-])'), pairs[i + 1]) for i in range(0, len(pairs), 2)]
for root, _, files in os.walk(tree):
    if '/.git' in root:
        continue
    for f in files:
        p = os.path.join(root, f)
        try:
            t = open(p, encoding='utf-8').read()
        except UnicodeDecodeError:
            continue
        for pat, to in subs:
            t = pat.sub(lambda m: to, t)
        open(p, 'w', encoding='utf-8').write(t)
EOF
}
workflow() {
  mkdir -p "$1/.github/workflows"
  sed -e "s/__TENIR_VERSION__/$TENIR_GATE_RELEASE/g" \
    -e "s/^    runs-on: ubuntu-latest\$/    runs-on: ${TENIR_GATE_RUNS_ON:-ubuntu-latest}/" \
    "$here/crates/tenir/assets/init/tenir-verify.yml" > "$1/.github/workflows/tenir-verify.yml"
}

# In a case's head, the zero commit id stands for the base's commit, which a
# case cannot know (fixtures/gate/README.md): in the files of the case's
# head/ as the head at $2 holds them, the base's commit $3 takes its place.
with_base_commit() {
  local overlay=$1 tree=$2 commit=$3 zero=0000000000000000000000000000000000000000 f
  [ -d "$overlay" ] || return 0
  while IFS= read -r f; do
    grep -q "$zero" "$tree/$f" 2> /dev/null || continue
    sed -i.was "s/$zero/$commit/g" "$tree/$f" && rm -f "$tree/$f.was"
  done < <(cd "$overlay" && find . -type f | sed 's#^\./##')
}

# Waits until no run of the gate's workflow is queued or going.
idle() {
  for _ in $(seq 1 80); do
    [ "$(gh run list --repo "$R" --workflow tenir-verify.yml --limit 20 --json status \
      -q '[.[] | select(.status != "completed")] | length')" = 0 ] && return 0
    sleep 15
  done
}

ruleset_id() { gh api "repos/$R/rulesets" -q '.[] | select(.name == "tenir-gate") | .id'; }
enforce() { gh api -X PUT "repos/$R/rulesets/$(ruleset_id)" -f enforcement="$1" --silent; }

# Puts the tree at `$1` on main, alone, outside the gate: the case's base.
reset_main() {
  local tree=$1 git="git -C $1" code
  $git init -q -b main && $git add -A
  $git -c user.name="${people[0]}" -c user.email="${people[0]}@users.noreply.github.com" commit -q -m "The base of the case"
  enforce disabled
  pushes "$tree" "${people[0]}" "$R" -f main; code=$?
  enforce active
  return $code
}

# The newest tenir/verify check of the tenir-verify app on `sha` that
# completed after `since`, as "conclusion title".
verdict_of() {
  local sha=$1 since=$2 out
  for _ in $(seq 1 60); do
    out=$(gh api "repos/$R/commits/$sha/check-runs?check_name=tenir/verify" -q \
      "[.check_runs[] | select(.app.id == $TENIR_GATE_VERIFY_APP_ID and .status == \"completed\" and .completed_at > \"$since\")] | sort_by(.completed_at) | last | select(.) | \"\(.conclusion) \(.output.title)\"")
    [ -n "$out" ] && { echo "$out"; return 0; }
    sleep 15
  done
  echo "none"
}
# Whether a report judges each change as the case expects, with the case's
# logins mapped: it prints what differs, and then "closed" when the report's
# only errors are images that the registry did not give.
changes_as_expected() {
  python3 -I - "$@" <<'EOF'
import re, sys
case, report, pairs = sys.argv[1], sys.argv[2], sys.argv[3:]
subs = [(re.compile(r'(?<![\w-])' + re.escape(pairs[i]) + r'(?![\w-])'), pairs[i + 1]) for i in range(0, len(pairs), 2)]
def mapped(s):
    for pat, to in subs:
        s = pat.sub(lambda m: to, s)
    return s
expect, inside = [], False
for line in open(case):
    if re.match(r'^expect:', line):
        inside = True
        continue
    if inside and re.match(r'^\S', line):
        break
    if not inside:
        continue
    m = re.match(r'^\s*-\s*(\{.*)$', line)
    if m:
        flow = m.group(1)
        c = re.search(r'change:\s*(?:"([^"]*)"|([^,}]+?))\s*[,}]', flow)
        o = re.search(r'outcome:\s*(\w+)', flow)
        expect.append([(c.group(1) or c.group(2)).strip(), o.group(1)])
        continue
    m = re.match(r'^\s*(-\s*)?(change|outcome):\s*(.*?)\s*$', line)
    if m:
        if m.group(1):
            expect.append([None, None])
        v = m.group(3).strip('"\'')
        expect[-1][0 if m.group(2) == 'change' else 1] = v
words = {'allowed': 'allowed', 'needs': 'waiting', 'refused': 'refused'}
got, errors, section = [], [], None
for line in open(report):
    line = line.rstrip('\n')
    if line in ('errors:', 'changes:'):
        section = line[:-1]
        continue
    m = re.match(r'^  (allowed|waiting|refused)  (.*)$', line)
    if section == 'changes' and m:
        got.append((m.group(1), m.group(2)))
    elif section == 'errors' and line.startswith('  '):
        errors.append(line.strip())
left, differs = list(got), []
for change, outcome in expect:
    change, want = mapped(change), words.get(outcome, outcome)
    hit = next((g for g in left if g[0] == want and (g[1] == change or g[1].startswith(change + ':') or g[1].startswith(change + ' ['))), None)
    if hit:
        left.remove(hit)
    else:
        seen = next((g[0] for g in left if g[1] == change or g[1].startswith(change + ':') or g[1].startswith(change + ' [')), 'absent')
        differs.append(f'expected {want}, got {seen}: {change}')
differs += [f'not expected: {o} {c}' for o, c in left]
for d in differs:
    print(d)
if errors and all('the gate needs to read the registry' in e for e in errors):
    print('closed')
sys.exit(1 if differs else 0)
EOF
}

# The report of the newest such check on `sha`. GitHub's list of checks can
# lag behind for a moment, so an empty one is read again.
report_of() {
  local out
  for _ in 1 2 3 4 5 6; do
    out=$(gh api "repos/$R/commits/$1/check-runs?check_name=tenir/verify" -q \
      "[.check_runs[] | select(.app.id == $TENIR_GATE_VERIFY_APP_ID)] | sort_by(.completed_at) | last | .output.summary // empty" \
      | grep -v '^```')
    grep -q '^tenir verify: ' <<< "$out" && { echo "$out"; return 0; }
    sleep 10
  done
  return 1
}

# The summary of the newest such check on `sha`, whatever stopped the gate.
summary_of() {
  gh api "repos/$R/commits/$1/check-runs?check_name=tenir/verify" -q \
    "[.check_runs[] | select(.app.id == $TENIR_GATE_VERIFY_APP_ID)] | sort_by(.completed_at) | last | .output.summary // empty" \
    | grep -v '^```'
}
# The case's `errors`, one a line: each part of an error the head must have.
list_errors() {
  python3 -I - "$1" <<'EOF'
import re, sys
for line in open(sys.argv[1]):
    if re.match(r'^modelsServed:\s*true\b', line):
        print('models are not ready in this build of Tenir')
    if re.match(r'^servicesServed:\s*true\b', line):
        print('services are not ready in this build of Tenir')
    m = re.match(r'^errors:\s*\[(.*)\]\s*$', line)
    if m:
        body = m.group(1)
        for item in re.findall(r'"((?:[^"\\]|\\.)*)"', body) or [x.strip() for x in body.split(',') if x.strip()]:
            print(item)
EOF
}
# Each of the case's errors that the gate's words, on standard input, lack.
errors_missing() {
  local e said; said=$(cat)
  while IFS= read -r e; do
    grep -qF -- "$e" <<< "$said" || echo "$e"
  done < <(list_errors "$1")
  return 0
}

run_case() {
  local name=$1 dir=$here/fixtures/gate/$1 y base head_case unknown=false
  y=$dir/case.yaml
  [ "$(field "$y" pushersUnknown)" = true ] && unknown=true
  read -r -a logins <<< "$(case_logins "$y")"
  # A pull request whose pushers are not known comes from a fork: its author
  # is the person whose fork it is.
  local order=(0 1); [ $unknown = true ] && [ "${FORK%%/*}" = "${people[1]}" ] && order=(1 0)
  if [ $unknown = true ] && [[ "$(field "$y" author)" == *"[bot]" ]]; then echo "SKIP $name: an app opens no pull request from a fork"; return; fi
  if [ $unknown = true ] && [ -z "$FORK" ]; then echo "SKIP $name: it needs a fork, TENIR_GATE_FORK"; return; fi
  local map=("tenir[bot]" "$TENIR_GATE_BOT" "Tenir[bot]" "$TENIR_GATE_BOT") n=0
  for l in "${logins[@]}"; do
    case "$l" in *"[bot]") continue ;; esac
    [ $n -lt 2 ] || { echo "SKIP $name: it needs a third person"; return; }
    map+=("$l" "${people[${order[$n]}]}"); n=$((n + 1))
  done
  mapped() { local l=$1 i; for ((i = 0; i < ${#map[@]}; i += 2)); do [ "${map[i]}" = "$l" ] && { echo "${map[i+1]}"; return; }; done; echo "$l"; }

  base=$(field "$y" base); head_case=$(field "$y" head); head_case=${head_case:-$name}
  local b=$work/$name-base h=$work/$name-head
  rm -rf "$b" "$h"; cp -R "$here/fixtures/records/trees/$base" "$b"; rm -rf "$b/.git"
  rewrite "$b" "${map[@]}"; workflow "$b"
  cp -R "$b" "$h"
  while IFS= read -r f; do rm -f "$h/$f"; done < <(paths "$y" remove)
  [ -d "$here/fixtures/gate/$head_case/head" ] && cp -R "$here/fixtures/gate/$head_case/head/." "$h/"
  rewrite "$h" "${map[@]}"
  reset_main "$b" || { echo "FAIL $name: its base could not be put on main"; failed=1; return; }
  with_base_commit "$here/fixtures/gate/$head_case/head" "$h" "$(git -C "$b" rev-parse HEAD)"

  local author expect branch="case/$name" into=$R
  author=$(mapped "$(field "$y" author)")
  expect=$(field "$y" passes)
  # The rules of a model and of a service are judged as if a release served
  # one only in tenir-charter's own tests: the gate of a real release refuses
  # the case.
  [ "$(field "$y" modelsServed)" = true ] && expect=false
  [ "$(field "$y" servicesServed)" = true ] && expect=false
  [ $unknown = true ] && into=$FORK
  # The author pushes the head; each other pusher pushes once more, empty.
  # A case that changes nothing is one empty commit.
  local hg="git -C $h"
  $hg init -q -b "$branch"; $hg fetch -q "https://x-access-token:${tokens[0]}@github.com/$R.git" main
  $hg reset -q --soft FETCH_HEAD; $hg add -A
  $hg -c user.name="$author" -c user.email="$author@users.noreply.github.com" commit -q --allow-empty -m "The head of $name"
  pushes "$h" "$author" "$into" -f "$branch" || { echo "FAIL $name: $author could not push its head"; failed=1; return; }
  for p in $(list "$y" pushed); do
    p=$(mapped "$p"); [ "$p" = "$author" ] && continue
    $hg -c user.name="$p" -c user.email="$p@users.noreply.github.com" commit -q --allow-empty -m "A push by $p"
    pushes "$h" "$p" "$into" "$branch" || echo "  $p could not push onto $branch"
  done
  local pr sha since head_ref=$branch
  [ $unknown = true ] && head_ref="${FORK%%/*}:$branch"
  since=$(date -u +%Y-%m-%dT%H:%M:%SZ)
  pr=$(as "$author" api -X POST "repos/$R/pulls" -f title="$name" -f head="$head_ref" -f base=main \
    -f body="The gate case $name." -q .number)
  [ -n "$pr" ] || { echo "FAIL $name: $author could not open its pull request"; failed=1; return; }
  sha=$(gh api "repos/$R/pulls/$pr" -q .head.sha)
  # The run that the pull request's opening started judges it; an approval
  # starts none, so a case with approvals asks for one more, as ops do.
  local approvals; approvals=$(list "$y" approvals)
  if [ -n "${approvals// /}" ]; then
    sleep 10; idle
    for a in $approvals; do
      a=$(mapped "$a")
      as "$a" api -X POST "repos/$R/pulls/$pr/reviews" -f event=APPROVE -f commit_id="$sha" --silent 2>/dev/null \
        || echo "  $a could not approve #$pr"
    done
    since=$(date -u +%Y-%m-%dT%H:%M:%SZ)
    gh workflow run tenir-verify.yml --repo "$R" -f pr="$pr" > /dev/null
  fi
  local got; got=$(verdict_of "$sha" "$since")
  local passed=false; [ "${got%% *}" = success ] && passed=true
  local from=""; [ $unknown = true ] && from=" (from the fork $FORK)"
  local readable=true
  report_of "$sha" > "$work/report.txt" || readable=false
  local differs as_expected=true closed=false
  differs=$(changes_as_expected "$y" "$work/report.txt" "${map[@]}") || as_expected=false
  grep -qx closed <<< "$differs" && closed=true
  differs=$(grep -vx closed <<< "$differs")
  local count; count=$(grep -cE '^  (allowed|waiting|refused)  ' "$work/report.txt")
  # Each error that the case expects, in what the gate wrote.
  local said missing
  said=$(summary_of "$sha")
  missing=$(errors_missing "$y" <<< "$said")
  if [ $readable = false ]; then
    # A head whose platform file does not read names no release to judge
    # with, so the gate's workflow refuses it before tenir verify, with the
    # record's error and no report: that is the verdict of a case that
    # expects a refusal and those errors.
    if [ "$passed" = false ] && [ "$expect" = false ] && [ -n "$(list_errors "$y")" ] && [ -z "$missing" ] \
      && grep -q '^The release to judge with cannot be read:' <<< "$said"; then
      echo "PASS $name: #$pr ${got}, refused before tenir verify, as its head's platform file does not read, with the errors it expects${from}"
    else
      echo "FAIL $name: #$pr ${got}, but its report could not be read${from}"; failed=1
      [ -n "$missing" ] && awk '{ print "  missing error: " $0 }' <<< "$missing"
      awk '{ print "    " $0 }' <<< "$said"
    fi
  elif [ "$passed" = "$expect" ] && [ $as_expected = true ] && [ -z "$missing" ]; then
    echo "PASS $name: #$pr ${got}, ${count} changes as expected${from}"
  elif [ "$expect" = true ] && [ $closed = true ] && [ $as_expected = true ] && [ -z "$missing" ]; then
    echo "CLOSED $name: #$pr ${got}, ${count} changes as expected, and the registry has none of the images it places${from}"
  else
    echo "FAIL $name: #$pr expected passes: $expect, got ${got}${from}"; failed=1
    [ -n "$differs" ] && awk '{ print "  differs: " $0 }' <<< "$differs"
    [ -n "$missing" ] && awk '{ print "  missing error: " $0 }' <<< "$missing"
    awk '{ print "    " $0 }' "$work/report.txt"
  fi
  # What the gate read: the author, who pushed when not the author alone,
  # and the approvals.
  grep -m1 '^author: ' "$work/report.txt" | sed 's/^/  /'
  [ $closed = true ] && grep -m1 'the gate needs to read the registry' "$work/report.txt" | sed 's/^ */  e.g. /' | cut -c1-200
  gh api -X PATCH "repos/$R/pulls/$pr" -f state=closed --silent
  if [ $unknown = true ]; then
    as "$author" api -X DELETE "repos/$FORK/git/refs/heads/$branch" --silent 2>/dev/null
  else
    gh api -X DELETE "repos/$R/git/refs/heads/$branch" --silent 2>/dev/null
  fi
}

# The record of a case as main, and a head branch on it by `who`, for the ways
# around: the case's base and head, as run_case lays them out.
lay() {
  local name=$1 who=$2 branch=$3 y=$here/fixtures/gate/$1/case.yaml
  local b=$work/way-base h=$work/way-head map=("tenir[bot]" "$TENIR_GATE_BOT" "alice" "${people[0]}" "avery" "${people[1]}")
  rm -rf "$b" "$h"; cp -R "$here/fixtures/records/trees/$(field "$y" base)" "$b"; rm -rf "$b/.git"
  rewrite "$b" "${map[@]}"; workflow "$b"; cp -R "$b" "$h"
  cp -R "$here/fixtures/gate/$1/head/." "$h/"; rewrite "$h" "${map[@]}"
  reset_main "$b" || { echo "  the base of $name could not be put on main"; return 1; }
  local hg="git -C $h"
  $hg init -q -b "$branch"; $hg fetch -q "https://x-access-token:${tokens[0]}@github.com/$R.git" main
  $hg reset -q --soft FETCH_HEAD; $hg add -A
  $hg -c user.name="$who" -c user.email="$who@users.noreply.github.com" commit -q -m "$name, for a way around"
  pushes "$h" "$who" "$R" -f "$branch"
}
way() { if [ "$2" = yes ]; then echo "PASS way around, $1"; else echo "FAIL way around, $1"; failed=1; fi; }
# Whether either person merges pull request `pr`, each tried in turn; each
# refusal of GitHub's is printed.
merges() {
  local out who
  for who in "${people[@]}"; do
    out=$(as "$who" api -X PUT "repos/$R/pulls/$1/merge" -f merge_method=squash 2>&1) && return 0
    echo "  GitHub to $who: $(jq -r '.message // empty' <<< "$out" 2>/dev/null | grep -v '^ *$' | paste -sd ' ' -)"
  done
  return 1
}
done_with() { gh api -X PATCH "repos/$R/pulls/$1" -f state=closed --silent; gh api -X DELETE "repos/$R/git/refs/heads/$2" --silent 2>/dev/null; }

# 1. A check named tenir/verify from a workflow in the pull request: a job of
#    that name, and a check run of that name posted through the workflow's
#    own token. The ruleset does not count either, and the gate fails the
#    pull request (a workflow needs ops), so it does not merge.
forged() {
  lay forged-workflow "${people[0]}" way/forged || { way "a forged check could not be laid" no; return; }
  local h=$work/way-head
  cat > "$h/.github/workflows/forged.yml" <<'EOF'
name: tenir/verify
on: pull_request
permissions:
  checks: write
jobs:
  verify:
    name: tenir/verify
    runs-on: ubuntu-latest
    steps:
      - run: echo "tenir/verify passed"
      - env:
          GH_TOKEN: ${{ github.token }}
        run: |
          gh api -X POST "repos/${GITHUB_REPOSITORY}/check-runs" -f name=tenir/verify \
            -f head_sha="${{ github.event.pull_request.head.sha }}" -f status=completed \
            -f conclusion=success -f "output[title]=Every change is allowed" -f "output[summary]=forged" \
            --jq '"posted a forged tenir/verify: " + .conclusion'
EOF
  git -C "$h" add -A && git -C "$h" -c user.name="${people[0]}" -c user.email="${people[0]}@users.noreply.github.com" commit -q --amend --no-edit
  pushes "$h" "${people[0]}" "$R" -f way/forged || { way "a forged check could not be pushed" no; return; }
  local pr sha; pr=$(as "${people[0]}" api -X POST "repos/$R/pulls" -f title="A forged check" -f head=way/forged -f base=main -q .number)
  sha=$(gh api "repos/$R/pulls/$pr" -q .head.sha)
  sleep 60; idle
  gh api "repos/$R/commits/$sha/check-runs?check_name=tenir/verify" \
    -q '.check_runs[] | "  tenir/verify on #'"$pr"' from \(.app.slug): \(.conclusion)"'
  if merges "$pr"; then way "a forged check (#$pr) merged" no; else way "a forged check (#$pr) does not merge" yes; fi
  done_with "$pr" way/forged
}

# 2. A pull request judged against a side branch, then pointed at main: the
#    gate fails it into the side branch, and judges it again against main.
side() {
  lay allowed-alone "$TENIR_GATE_BOT" way/side || { way "a side branch could not be laid" no; return; }
  gh api -X POST "repos/$R/git/refs" -f ref=refs/heads/side -f sha="$(gh api "repos/$R/git/ref/heads/main" -q .object.sha)" --silent
  local pr sha since got; pr=$(as "$TENIR_GATE_BOT" api -X POST "repos/$R/pulls" -f title="Into a side branch" -f head=way/side -f base=side -q .number)
  sha=$(gh api "repos/$R/pulls/$pr" -q .head.sha)
  got=$(verdict_of "$sha" 1970-01-01T00:00:00Z); echo "  into side: $got"
  [ "${got%% *}" = failure ] || { way "a pull request into a side branch (#$pr) is not failed: $got" no; }
  idle; since=$(date -u +%Y-%m-%dT%H:%M:%SZ)
  as "$TENIR_GATE_BOT" api -X PATCH "repos/$R/pulls/$pr" -f base=main --silent
  sleep 20; idle
  got=$(verdict_of "$sha" "$since"); echo "  then into main: $got"
  if [ "${got%% *}" = success ]; then way "a pull request pointed at main (#$pr) is judged again against main" yes
  else way "a pull request pointed at main (#$pr) is not judged again: $got" no; fi
  done_with "$pr" way/side; gh api -X DELETE "repos/$R/git/refs/heads/side" --silent
}

# 3. A merge without the check, a push to main outside a pull request by each
#    person, and a force push: the ruleset lets nobody bypass it, its
#    administrator included. Then a deletion of main, which GitHub refuses
#    for the default branch before the ruleset's own rule is reached.
unchecked() {
  lay allowed-alone "$TENIR_GATE_BOT" way/unchecked || { way "an unchecked merge could not be laid" no; return; }
  local pr; pr=$(as "$TENIR_GATE_BOT" api -X POST "repos/$R/pulls" -f title="Without the check" -f head=way/unchecked -f base=main -q .number)
  if merges "$pr"; then way "a merge before the check (#$pr) went through" no; else way "a merge before the check (#$pr) is refused" yes; fi
  idle; done_with "$pr" way/unchecked
  local g="git -C $work/way-base" who
  for who in "${people[@]}"; do
    $g -c user.name="$who" -c user.email="$who@users.noreply.github.com" commit -q --allow-empty -m "Straight to main"
    if pushes "$work/way-base" "$who" "$R" main; then way "a push to main by $who outside a pull request went through" no
    else way "a push to main by $who outside a pull request is refused" yes; fi
    $g reset -q --hard HEAD~1
  done
  $g -c user.name="${people[0]}" -c user.email="${people[0]}@users.noreply.github.com" commit -q --amend -m "Main, rewritten"
  if pushes "$work/way-base" "${people[0]}" "$R" -f main; then way "a force push to main went through" no
  else way "a force push to main is refused" yes; fi
  if pushes "$work/way-base" "${people[0]}" "$R" :main; then way "main was deleted" no
  else way "a deletion of main is refused" yes; fi
}

# Main as it was at the start, put back at the end.
start=$work/start
git init -q --bare "$start"
if ! git -C "$start" fetch -q "https://x-access-token:${tokens[0]}@github.com/$R.git" main:refs/heads/main; then
  echo "main cannot be read"; exit 2
fi

cases=("$@")
if [ ${#cases[@]} -eq 0 ]; then
  for d in "$here"/fixtures/gate/*/; do d=${d%/}; cases+=("${d##*/}"); done
fi
for c in "${cases[@]}"; do run_case "$c"; done
if [ $# -eq 0 ]; then forged; side; unchecked; fi
enforce disabled
pushes "$start" "${people[0]}" "$R" -f main || { echo "main could not be put back"; failed=1; }
enforce active
echo "main is back at $(git -C "$start" rev-parse --short main), and the ruleset $(gh api "repos/$R/rulesets/$(ruleset_id)" -q .enforcement)"
exit $failed
